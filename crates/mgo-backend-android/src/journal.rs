//! Durable, redacted request-intent and idempotency journal.
//!
//! Callers write the intent before backend I/O and append the outcome afterward.
//! Only caller-supplied, already-redacted metadata is persisted. Media bytes,
//! clipboard/text/key values, UI text, serials and human proofs are never accepted
//! by this API. An interrupted request remains unknown and is never blindly retried.

use crate::AndroidError;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{File, OpenOptions},
    io::{BufRead, BufReader, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::Mutex,
};

const MAX_JOURNAL_BYTES: u64 = 64 * 1024 * 1024;
const MAX_RECORD_BYTES: usize = 64 * 1024;
const MAX_IDEMPOTENCY_KEY_BYTES: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestState {
    InProgress,
    Succeeded,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JournalRecord {
    pub sequence: u64,
    pub at_ms: u64,
    pub request_id: String,
    pub correlation_id: String,
    pub idempotency_key: Option<String>,
    /// SHA-256 of domain-separated canonical request content.
    pub fingerprint: String,
    /// Closed operation name, never a user-controlled free-form string.
    pub operation: String,
    pub state: RequestState,
    pub error_code: Option<String>,
    /// Optional small, redacted response metadata. No observation payloads.
    pub redacted_response: Option<serde_json::Value>,
}

#[derive(Debug, Clone)]
pub struct RequestRecord {
    pub request_id: String,
    pub correlation_id: String,
    pub fingerprint: String,
    pub operation: String,
    pub state: RequestState,
    pub error_code: Option<String>,
    pub redacted_response: Option<serde_json::Value>,
    pub unknown_after_interruption: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BeginOutcome {
    Admitted,
    Replay(RequestRecord),
    Unknown(RequestRecord),
}

struct JournalState {
    file: File,
    /// Idempotency-key index used for replay/conflict decisions.
    records: BTreeMap<String, RequestRecord>,
    /// Request-ID index used to complete intents even when no idempotency key
    /// was supplied. Without this, a terminal record would lose its canonical
    /// fingerprint and make the journal unreadable after restart.
    requests: BTreeMap<String, RequestRecord>,
    sequence: u64,
}

#[derive(Debug)]
pub struct RequestJournal {
    path: PathBuf,
    state: Mutex<JournalState>,
}

impl RequestJournal {
    pub fn open(path: impl Into<PathBuf>) -> Result<Self, AndroidError> {
        let path = path.into();
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options
            .open(&path)
            .map_err(|_| AndroidError::JournalFailed)?;
        let metadata = file.metadata().map_err(|_| AndroidError::JournalFailed)?;
        if metadata.len() > MAX_JOURNAL_BYTES {
            return Err(AndroidError::JournalFailed);
        }
        let mut records = BTreeMap::new();
        let mut requests = BTreeMap::new();
        let mut sequence = 0;
        if metadata.len() > 0 {
            let reader = BufReader::new(file.try_clone().map_err(|_| AndroidError::JournalFailed)?);
            for line in reader.lines() {
                let line = line.map_err(|_| AndroidError::JournalFailed)?;
                if line.len() > MAX_RECORD_BYTES {
                    return Err(AndroidError::JournalFailed);
                }
                let record: JournalRecord =
                    serde_json::from_str(&line).map_err(|_| AndroidError::JournalFailed)?;
                validate_record(&record)?;
                sequence = sequence.max(record.sequence);
                let request_record = RequestRecord {
                    request_id: record.request_id.clone(),
                    correlation_id: record.correlation_id.clone(),
                    fingerprint: record.fingerprint.clone(),
                    operation: record.operation.clone(),
                    state: record.state,
                    error_code: record.error_code.clone(),
                    redacted_response: record.redacted_response.clone(),
                    unknown_after_interruption: record.state == RequestState::InProgress,
                };
                if let Some(key) = &record.idempotency_key {
                    records.insert(key.clone(), request_record.clone());
                }
                requests.insert(record.request_id, request_record);
            }
        }
        Ok(Self {
            path,
            state: Mutex::new(JournalState {
                file,
                records,
                requests,
                sequence,
            }),
        })
    }

    pub fn fingerprint(canonical_request: &[u8]) -> Result<String, AndroidError> {
        if canonical_request.is_empty() || canonical_request.len() > MAX_RECORD_BYTES {
            return Err(AndroidError::InvalidRequest);
        }
        let mut hash = Sha256::new();
        hash.update(b"mgo-android-request-v1\0");
        hash.update(canonical_request);
        Ok(format!("{:x}", hash.finalize()))
    }

    /// Returns whether this request was newly admitted. Replay/unknown calls do
    /// not append a second intent and must not perform I/O.
    pub fn begin(
        &self,
        request_id: &str,
        correlation_id: &str,
        idempotency_key: Option<&str>,
        fingerprint: &str,
        operation: &str,
    ) -> Result<BeginOutcome, AndroidError> {
        validate_identifiers(
            request_id,
            correlation_id,
            idempotency_key,
            fingerprint,
            operation,
        )?;
        if let Some(key) = idempotency_key {
            let state = self.state.lock().map_err(|_| AndroidError::JournalFailed)?;
            if let Some(record) = state.records.get(key) {
                if record.fingerprint != fingerprint || record.operation != operation {
                    return Err(AndroidError::IdempotencyConflict);
                }
                return Ok(match record.state {
                    RequestState::InProgress => BeginOutcome::Unknown(record.clone()),
                    RequestState::Succeeded | RequestState::Failed => {
                        BeginOutcome::Replay(record.clone())
                    }
                });
            }
        }
        let mut state = self.state.lock().map_err(|_| AndroidError::JournalFailed)?;
        // Recheck after acquiring the lock so concurrent duplicate keys cannot
        // both pass the first lookup.
        if let Some(key) = idempotency_key {
            if let Some(record) = state.records.get(key) {
                if record.fingerprint != fingerprint || record.operation != operation {
                    return Err(AndroidError::IdempotencyConflict);
                }
                return Ok(match record.state {
                    RequestState::InProgress => BeginOutcome::Unknown(record.clone()),
                    RequestState::Succeeded | RequestState::Failed => {
                        BeginOutcome::Replay(record.clone())
                    }
                });
            }
        }
        state.sequence = state
            .sequence
            .checked_add(1)
            .ok_or(AndroidError::JournalFailed)?;
        let record = JournalRecord {
            sequence: state.sequence,
            at_ms: crate::human::now_ms(),
            request_id: request_id.into(),
            correlation_id: correlation_id.into(),
            idempotency_key: idempotency_key.map(str::to_string),
            fingerprint: fingerprint.into(),
            operation: operation.into(),
            state: RequestState::InProgress,
            error_code: None,
            redacted_response: None,
        };
        append_record(&mut state, &self.path, &record)?;
        let request_record = RequestRecord {
            request_id: record.request_id,
            correlation_id: record.correlation_id,
            fingerprint: record.fingerprint,
            operation: record.operation,
            state: record.state,
            error_code: None,
            redacted_response: None,
            unknown_after_interruption: true,
        };
        if let Some(key) = idempotency_key {
            state
                .records
                .insert(key.to_string(), request_record.clone());
        }
        state
            .requests
            .insert(request_record.request_id.clone(), request_record);
        Ok(BeginOutcome::Admitted)
    }

    pub fn complete(
        &self,
        idempotency_key: Option<&str>,
        request_id: &str,
        state: RequestState,
        error_code: Option<&str>,
        redacted_response: Option<serde_json::Value>,
    ) -> Result<(), AndroidError> {
        validate_completion(request_id, state, error_code, redacted_response.as_ref())?;
        let mut journal = self.state.lock().map_err(|_| AndroidError::JournalFailed)?;
        let prior = match idempotency_key {
            Some(key) => journal.records.get(key).cloned(),
            None => journal.requests.get(request_id).cloned(),
        }
        .ok_or(AndroidError::JournalFailed)?;
        if prior.request_id != request_id || prior.state != RequestState::InProgress {
            return Err(AndroidError::JournalFailed);
        }
        journal.sequence = journal
            .sequence
            .checked_add(1)
            .ok_or(AndroidError::JournalFailed)?;
        let record = JournalRecord {
            sequence: journal.sequence,
            at_ms: crate::human::now_ms(),
            request_id: request_id.into(),
            correlation_id: prior.correlation_id.clone(),
            idempotency_key: idempotency_key.map(str::to_string),
            fingerprint: prior.fingerprint.clone(),
            operation: prior.operation.clone(),
            state,
            error_code: error_code.map(str::to_string),
            redacted_response,
        };
        append_record(&mut journal, &self.path, &record)?;
        let request_record = RequestRecord {
            request_id: record.request_id.clone(),
            correlation_id: record.correlation_id.clone(),
            fingerprint: record.fingerprint.clone(),
            operation: record.operation.clone(),
            state: record.state,
            error_code: record.error_code.clone(),
            redacted_response: record.redacted_response.clone(),
            unknown_after_interruption: false,
        };
        if let Some(key) = idempotency_key {
            journal
                .records
                .insert(key.to_string(), request_record.clone());
        }
        journal
            .requests
            .insert(request_record.request_id.clone(), request_record);
        Ok(())
    }

    pub fn records(&self) -> Result<Vec<RequestRecord>, AndroidError> {
        let state = self.state.lock().map_err(|_| AndroidError::JournalFailed)?;
        Ok(state.records.values().cloned().collect())
    }
}

fn append_record(
    state: &mut JournalState,
    path: &Path,
    record: &JournalRecord,
) -> Result<(), AndroidError> {
    let line = serde_json::to_vec(record).map_err(|_| AndroidError::JournalFailed)?;
    if line.len() > MAX_RECORD_BYTES {
        return Err(AndroidError::JournalFailed);
    }
    if state
        .file
        .metadata()
        .map_err(|_| AndroidError::JournalFailed)?
        .len()
        .saturating_add(line.len() as u64 + 1)
        > MAX_JOURNAL_BYTES
    {
        return Err(AndroidError::JournalFailed);
    }
    state
        .file
        .seek(SeekFrom::End(0))
        .and_then(|_| state.file.write_all(&line))
        .and_then(|_| state.file.write_all(b"\n"))
        .and_then(|_| state.file.sync_data())
        .map_err(|_| AndroidError::JournalFailed)
}

fn validate_record(record: &JournalRecord) -> Result<(), AndroidError> {
    validate_identifiers(
        &record.request_id,
        &record.correlation_id,
        record.idempotency_key.as_deref(),
        &record.fingerprint,
        &record.operation,
    )?;
    validate_completion(
        &record.request_id,
        record.state,
        record.error_code.as_deref(),
        record.redacted_response.as_ref(),
    )
}

fn validate_identifiers(
    request_id: &str,
    correlation_id: &str,
    idempotency_key: Option<&str>,
    fingerprint: &str,
    operation: &str,
) -> Result<(), AndroidError> {
    if !valid_identifier(request_id)
        || !valid_identifier(correlation_id)
        || fingerprint.len() != 64
        || !fingerprint
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        || !valid_operation(operation)
        || idempotency_key.is_some_and(|key| {
            key.is_empty() || key.len() > MAX_IDEMPOTENCY_KEY_BYTES || !valid_identifier(key)
        })
    {
        return Err(AndroidError::InvalidRequest);
    }
    Ok(())
}

fn validate_completion(
    request_id: &str,
    state: RequestState,
    error_code: Option<&str>,
    response: Option<&serde_json::Value>,
) -> Result<(), AndroidError> {
    if !valid_identifier(request_id)
        || (state == RequestState::Failed) != error_code.is_some()
        || error_code.is_some_and(|code| !valid_operation(code))
        || response.is_some_and(|value| {
            value.to_string().len() > MAX_RECORD_BYTES / 2
                || value.as_object().is_some_and(|object| {
                    object.keys().any(|key| {
                        matches!(
                            key.as_str(),
                            "bytes" | "text" | "clipboard" | "proof" | "serial" | "key"
                        )
                    })
                })
        })
    {
        return Err(AndroidError::InvalidRequest);
    }
    Ok(())
}

fn valid_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_IDEMPOTENCY_KEY_BYTES
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b':' | b'.'))
}

fn valid_operation(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte == b'_')
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_TEMP: AtomicU64 = AtomicU64::new(1);

    fn temp_journal() -> (PathBuf, RequestJournal) {
        let path = std::env::temp_dir().join(format!(
            "mgo-android-journal-{}-{}.jsonl",
            std::process::id(),
            NEXT_TEMP.fetch_add(1, Ordering::SeqCst)
        ));
        let journal = RequestJournal::open(&path).unwrap();
        (path, journal)
    }

    #[test]
    fn intent_is_durable_and_replay_does_not_repeat_io() {
        let (path, journal) = temp_journal();
        let fingerprint = RequestJournal::fingerprint(b"request").unwrap();
        assert_eq!(
            journal
                .begin("req-1", "corr-1", Some("key-1"), &fingerprint, "execute")
                .unwrap(),
            BeginOutcome::Admitted
        );
        let reopened = RequestJournal::open(&path).unwrap();
        assert!(matches!(
            reopened
                .begin("req-2", "corr-2", Some("key-1"), &fingerprint, "execute")
                .unwrap(),
            BeginOutcome::Unknown(_)
        ));
        journal
            .complete(
                Some("key-1"),
                "req-1",
                RequestState::Succeeded,
                None,
                Some(serde_json::json!({"ok": true})),
            )
            .unwrap();
        let reopened = RequestJournal::open(&path).unwrap();
        assert!(matches!(
            reopened
                .begin("req-1", "corr-1", Some("key-1"), &fingerprint, "execute")
                .unwrap(),
            BeginOutcome::Replay(_)
        ));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn request_without_idempotency_key_remains_readable_after_restart() {
        let (path, journal) = temp_journal();
        let fingerprint = RequestJournal::fingerprint(b"request-without-key").unwrap();
        journal
            .begin("req-1", "corr-1", None, &fingerprint, "observe")
            .unwrap();
        journal
            .complete(
                None,
                "req-1",
                RequestState::Succeeded,
                None,
                Some(serde_json::json!({"ok": true})),
            )
            .unwrap();

        let reopened = RequestJournal::open(&path).unwrap();
        assert!(reopened.records().unwrap().is_empty());
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn conflicting_fingerprint_and_sensitive_payloads_are_rejected() {
        let (path, journal) = temp_journal();
        let fingerprint = RequestJournal::fingerprint(b"request").unwrap();
        journal
            .begin("req-1", "corr-1", Some("key-1"), &fingerprint, "execute")
            .unwrap();
        assert_eq!(
            journal
                .begin("req-1", "corr-1", Some("key-1"), &fingerprint, "tap")
                .unwrap_err(),
            AndroidError::IdempotencyConflict
        );
        assert_eq!(
            journal
                .complete(
                    Some("key-1"),
                    "req-1",
                    RequestState::Succeeded,
                    None,
                    Some(serde_json::json!({"text": "secret"}))
                )
                .unwrap_err(),
            AndroidError::InvalidRequest
        );
        let _ = std::fs::remove_file(path);
    }
}
