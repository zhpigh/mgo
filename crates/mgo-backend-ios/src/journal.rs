use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::Mutex,
};

use mgo_core::phase1::error::ErrorCode;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::IosError;

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

const MAX_JOURNAL_BYTES: u64 = 16 * 1024 * 1024;
const MAX_LINE_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditKind {
    Discovery,
    PairingStarted,
    PairingConfirmed,
    Connected,
    PermissionChanged,
    ObservationCompleted,
    MutationStarted,
    MutationCompleted,
    LeaseAcquired,
    InputCompleted,
    TakeoverFenced,
    HumanGrantIssued,
    HumanInputCompleted,
    HumanGrantReleased,
    LeaseReleased,
    Reconnected,
    Recovered,
    Shutdown,
    OperationFailed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuditEvent {
    pub sequence: u64,
    pub at_ms: u64,
    pub request_id: String,
    pub correlation_id: String,
    pub device_id: String,
    pub session_id: Option<u64>,
    pub lease_id: Option<u64>,
    pub fence: Option<u64>,
    pub actor: String,
    pub kind: AuditKind,
    pub action_kind: Option<String>,
    pub error: Option<ErrorCode>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperationRecord {
    pub key: String,
    pub request_hash: String,
    pub response: Option<Value>,
    pub error: Option<ErrorCode>,
    pub at_ms: u64,
}

pub trait RuntimeJournal: Send + Sync + 'static {
    fn append_audit(&self, event: AuditEvent) -> Result<(), IosError>;
    fn lookup_operation(&self, key: &str) -> Result<Option<OperationRecord>, IosError>;
    fn store_operation(&self, record: OperationRecord) -> Result<(), IosError>;
    /// Highest durable audit sequence, used to continue append-only numbering
    /// after a runtime restart. In-memory and custom journals may default to 0.
    fn last_audit_sequence(&self) -> Result<u64, IosError> {
        Ok(0)
    }
    fn validate(&self) -> Result<(), IosError> {
        Ok(())
    }
}

#[derive(Default)]
pub struct MemoryJournal {
    audits: Mutex<Vec<AuditEvent>>,
    operations: Mutex<Vec<OperationRecord>>,
}

impl MemoryJournal {
    pub fn audit_events(&self) -> Vec<AuditEvent> {
        lock_unpoisoned(&self.audits).clone()
    }

    pub fn operation_records(&self) -> Vec<OperationRecord> {
        lock_unpoisoned(&self.operations).clone()
    }
}

impl RuntimeJournal for MemoryJournal {
    fn append_audit(&self, event: AuditEvent) -> Result<(), IosError> {
        lock_unpoisoned(&self.audits).push(event);
        Ok(())
    }

    fn lookup_operation(&self, key: &str) -> Result<Option<OperationRecord>, IosError> {
        Ok(lock_unpoisoned(&self.operations)
            .iter()
            .rev()
            .find(|record| record.key == key)
            .cloned())
    }

    fn store_operation(&self, record: OperationRecord) -> Result<(), IosError> {
        lock_unpoisoned(&self.operations).push(record);
        Ok(())
    }

    fn last_audit_sequence(&self) -> Result<u64, IosError> {
        Ok(lock_unpoisoned(&self.audits)
            .iter()
            .map(|event| event.sequence)
            .max()
            .unwrap_or(0))
    }
}

/// Append-only JSONL audit and terminal-operation journal. Each append is flushed
/// and synced before success is returned; corrupt/oversized journals fail closed.
pub struct JsonlJournal {
    audit_path: PathBuf,
    operation_path: PathBuf,
    lock: Mutex<()>,
}

impl JsonlJournal {
    pub fn new(base_path: impl AsRef<Path>) -> Self {
        let mut audit_path = base_path.as_ref().to_path_buf();
        audit_path.set_extension("audit.jsonl");
        let mut operation_path = base_path.as_ref().to_path_buf();
        operation_path.set_extension("operations.jsonl");
        Self {
            audit_path,
            operation_path,
            lock: Mutex::new(()),
        }
    }

    fn read_lines<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<Vec<T>, IosError> {
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(_) => return Err(IosError::LedgerUnavailable),
        };
        if bytes.len() as u64 > MAX_JOURNAL_BYTES {
            return Err(IosError::LedgerCorrupt);
        }
        let mut values = Vec::new();
        for line in bytes
            .split(|byte| *byte == b'\n')
            .filter(|line| !line.is_empty())
        {
            if line.len() > MAX_LINE_BYTES {
                return Err(IosError::LedgerCorrupt);
            }
            values.push(serde_json::from_slice(line).map_err(|_| IosError::LedgerCorrupt)?);
        }
        Ok(values)
    }

    fn append<T: Serialize>(path: &Path, value: &T) -> Result<(), IosError> {
        let mut bytes = serde_json::to_vec(value).map_err(|_| IosError::LedgerUnavailable)?;
        if bytes.len() > MAX_LINE_BYTES {
            return Err(IosError::LedgerCorrupt);
        }
        bytes.push(b'\n');
        let existing = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        if existing.saturating_add(bytes.len() as u64) > MAX_JOURNAL_BYTES {
            return Err(IosError::LedgerUnavailable);
        }
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .map_err(|_| IosError::LedgerUnavailable)?;
        file.write_all(&bytes)
            .map_err(|_| IosError::LedgerUnavailable)?;
        file.sync_all().map_err(|_| IosError::LedgerUnavailable)
    }
}

impl RuntimeJournal for JsonlJournal {
    fn append_audit(&self, event: AuditEvent) -> Result<(), IosError> {
        let _guard = lock_unpoisoned(&self.lock);
        Self::read_lines::<AuditEvent>(&self.audit_path)?;
        Self::append(&self.audit_path, &event)
    }

    fn lookup_operation(&self, key: &str) -> Result<Option<OperationRecord>, IosError> {
        let _guard = lock_unpoisoned(&self.lock);
        Ok(Self::read_lines::<OperationRecord>(&self.operation_path)?
            .into_iter()
            .rev()
            .find(|record| record.key == key))
    }

    fn store_operation(&self, record: OperationRecord) -> Result<(), IosError> {
        let _guard = lock_unpoisoned(&self.lock);
        Self::read_lines::<OperationRecord>(&self.operation_path)?;
        Self::append(&self.operation_path, &record)
    }

    fn last_audit_sequence(&self) -> Result<u64, IosError> {
        let _guard = lock_unpoisoned(&self.lock);
        Ok(Self::read_lines::<AuditEvent>(&self.audit_path)?
            .into_iter()
            .map(|event| event.sequence)
            .max()
            .unwrap_or(0))
    }

    fn validate(&self) -> Result<(), IosError> {
        let _guard = lock_unpoisoned(&self.lock);
        Self::read_lines::<AuditEvent>(&self.audit_path)?;
        Self::read_lines::<OperationRecord>(&self.operation_path)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event() -> AuditEvent {
        AuditEvent {
            sequence: 1,
            at_ms: 1,
            request_id: "request-1".into(),
            correlation_id: "correlation-1".into(),
            device_id: "ios-mock-1".into(),
            session_id: Some(1),
            lease_id: None,
            fence: Some(1),
            actor: "test".into(),
            kind: AuditKind::Discovery,
            action_kind: None,
            error: None,
        }
    }

    #[test]
    fn poisoned_memory_journal_recovers_without_losing_the_lock() {
        let journal = std::sync::Arc::new(MemoryJournal::default());
        let poisoned = journal.clone();
        let _ = std::thread::spawn(move || {
            let _guard = poisoned.audits.lock().unwrap();
            panic!("intentional poison");
        })
        .join();
        journal.append_audit(event()).unwrap();
        assert_eq!(journal.audit_events(), vec![event()]);
    }

    #[test]
    fn jsonl_journal_is_append_only_and_rejects_corruption() {
        let base = std::env::temp_dir().join(format!(
            "mgo-ios-journal-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let journal = JsonlJournal::new(&base);
        journal.append_audit(event()).unwrap();
        assert_eq!(journal.validate(), Ok(()));
        std::fs::write(base.with_extension("audit.jsonl"), b"not-json\n").unwrap();
        assert_eq!(journal.validate(), Err(IosError::LedgerCorrupt));
        std::fs::remove_file(base.with_extension("audit.jsonl")).unwrap();
        let _ = std::fs::remove_file(base.with_extension("operations.jsonl"));
    }
}
