use crate::domain::now_ms;
use crate::metrics::AuditMetrics;
use serde::{Deserialize, Serialize};
use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use uuid::Uuid;

/// Default maximum size of the active JSONL audit file before rotation (16 MiB).
pub const DEFAULT_AUDIT_MAX_BYTES: u64 = 16 * 1024 * 1024;
/// Minimum clamped size cap so misconfiguration (e.g. `0`) cannot break rotation.
pub const MIN_AUDIT_MAX_BYTES: u64 = 256;
/// Maximum clamped size cap so absurd values (e.g. `u64::MAX`) cannot exhaust disk.
pub const MAX_AUDIT_MAX_BYTES: u64 = 512 * 1024 * 1024;

/// Default number of rotated historical JSONL files retained (`audit.jsonl.1` .. `.3`).
pub const DEFAULT_AUDIT_MAX_ROTATIONS: usize = 3;
/// Minimum clamped number of rotated files retained.
pub const MIN_AUDIT_MAX_ROTATIONS: usize = 1;
/// Maximum clamped number of rotated files retained.
pub const MAX_AUDIT_MAX_ROTATIONS: usize = 32;

/// Environment variable overriding [`AuditRotationConfig::max_bytes`].
pub const ENV_AUDIT_MAX_BYTES: &str = "MGO_AUDIT_MAX_BYTES";
/// Environment variable overriding [`AuditRotationConfig::max_rotations`].
pub const ENV_AUDIT_MAX_ROTATIONS: &str = "MGO_AUDIT_MAX_ROTATIONS";

/// Bounded size-based JSONL audit rotation configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AuditRotationConfig {
    pub max_bytes: u64,
    pub max_rotations: usize,
}

impl Default for AuditRotationConfig {
    fn default() -> Self {
        Self {
            max_bytes: DEFAULT_AUDIT_MAX_BYTES,
            max_rotations: DEFAULT_AUDIT_MAX_ROTATIONS,
        }
    }
}

impl AuditRotationConfig {
    /// Creates a safely clamped rotation configuration so `0` or absurdly large
    /// values cannot break writes or exhaust disk space.
    pub fn new(max_bytes: u64, max_rotations: usize) -> Self {
        Self {
            max_bytes: max_bytes.clamp(MIN_AUDIT_MAX_BYTES, MAX_AUDIT_MAX_BYTES),
            max_rotations: max_rotations.clamp(MIN_AUDIT_MAX_ROTATIONS, MAX_AUDIT_MAX_ROTATIONS),
        }
    }

    /// Reads optional `MGO_AUDIT_MAX_BYTES` and `MGO_AUDIT_MAX_ROTATIONS` environment
    /// variables, falling back to safe defaults and clamping invalid/extreme values.
    pub fn from_env() -> Self {
        let max_bytes = std::env::var(ENV_AUDIT_MAX_BYTES).ok();
        let max_rotations = std::env::var(ENV_AUDIT_MAX_ROTATIONS).ok();
        Self::from_env_values(max_bytes.as_deref(), max_rotations.as_deref())
    }

    /// Deterministic parser for env override strings (also used by unit tests).
    pub fn from_env_values(max_bytes: Option<&str>, max_rotations: Option<&str>) -> Self {
        let parsed_bytes = max_bytes
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(DEFAULT_AUDIT_MAX_BYTES);
        let parsed_rotations = max_rotations
            .and_then(|s| s.trim().parse::<usize>().ok())
            .unwrap_or(DEFAULT_AUDIT_MAX_ROTATIONS);
        Self::new(parsed_bytes, parsed_rotations)
    }
}

/// Computes the rotated archive path `<base>.<index>` (e.g. `audit.jsonl.1`)
/// without disturbing the original file extension.
pub fn rotated_audit_path(base: &Path, index: usize) -> PathBuf {
    let mut os: OsString = base.as_os_str().to_os_string();
    os.push(format!(".{index}"));
    PathBuf::from(os)
}

fn remove_if_exists(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

fn move_file_replacing(src: &Path, dst: &Path) -> std::io::Result<()> {
    // Removing `dst` first ensures cross-platform replacement on Windows where
    // `std::fs::rename` fails with `AlreadyExists` if the target exists.
    remove_if_exists(dst)?;
    std::fs::rename(src, dst)
}

fn rotate_jsonl_files(base: &Path, max_rotations: usize) -> std::io::Result<()> {
    let keep = max_rotations.clamp(MIN_AUDIT_MAX_ROTATIONS, MAX_AUDIT_MAX_ROTATIONS);

    // Delete the oldest retained rotation and any leftover higher-index archives
    // if `max_rotations` was reduced between runs.
    remove_if_exists(&rotated_audit_path(base, keep))?;
    for extra in (keep + 1)..=MAX_AUDIT_MAX_ROTATIONS {
        let p = rotated_audit_path(base, extra);
        if p.exists() {
            remove_if_exists(&p)?;
        } else {
            break;
        }
    }

    // Shift `base.(k-1) -> base.k` down to `base.1 -> base.2`.
    for idx in (1..keep).rev() {
        let src = rotated_audit_path(base, idx);
        if src.exists() {
            let dst = rotated_audit_path(base, idx + 1);
            move_file_replacing(&src, &dst)?;
        }
    }

    // Move active `base -> base.1`.
    if base.exists() {
        let dst = rotated_audit_path(base, 1);
        move_file_replacing(base, &dst)?;
    }

    Ok(())
}

/// Redacted audit record: never stores raw free-text or frame content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditEntry {
    pub seq: u64,
    pub timestamp_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<Uuid>,
    pub device_id: String,
    pub actor: String,
    pub event_type: String,
    pub fence_epoch: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload_sha256: Option<String>,
    pub outcome_summary: String,
    pub is_mock: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditGap {
    pub from_ms: u64,
    pub to_ms: u64,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditReport {
    pub entries: Vec<AuditEntry>,
    pub gaps: Vec<AuditGap>,
    pub total_entries: usize,
    pub coverage_complete: bool,
}

#[derive(Debug)]
struct AuditInner {
    next_seq: u64,
    entries: Vec<AuditEntry>,
    gaps: Vec<AuditGap>,
    file_path: Option<PathBuf>,
    rotation: AuditRotationConfig,
}

/// Append-only JSONL audit journal with explicit coverage/gap accounting
/// and bounded size-based file rotation.
#[derive(Debug)]
pub struct AuditJournal {
    inner: Mutex<AuditInner>,
    current_file_bytes: AtomicU64,
    rotation_count: AtomicU64,
    total_entries: AtomicU64,
}

impl AuditJournal {
    pub fn in_memory() -> Self {
        Self {
            inner: Mutex::new(AuditInner {
                next_seq: 1,
                entries: Vec::new(),
                gaps: Vec::new(),
                file_path: None,
                rotation: AuditRotationConfig::default(),
            }),
            current_file_bytes: AtomicU64::new(0),
            rotation_count: AtomicU64::new(0),
            total_entries: AtomicU64::new(0),
        }
    }

    /// Opens (or creates) a JSONL audit journal using rotation parameters from
    /// environment variables (`MGO_AUDIT_MAX_BYTES`, `MGO_AUDIT_MAX_ROTATIONS`)
    /// or safe defaults (`16 MiB`, `3` rotations).
    pub fn open_jsonl(path: impl AsRef<Path>) -> Self {
        Self::open_jsonl_with_rotation(path, AuditRotationConfig::from_env())
    }

    /// Opens (or creates) a JSONL audit journal with an explicit rotation policy.
    pub fn open_jsonl_with_rotation(path: impl AsRef<Path>, rotation: AuditRotationConfig) -> Self {
        let path = path.as_ref().to_path_buf();
        let rotation = AuditRotationConfig::new(rotation.max_bytes, rotation.max_rotations);
        let mut inner = AuditInner {
            next_seq: 1,
            entries: Vec::new(),
            gaps: Vec::new(),
            file_path: Some(path.clone()),
            rotation,
        };

        // Load rotated archives oldest-to-newest (`base.N .. base.1`) followed by active `base`.
        let mut rotated_files = Vec::new();
        for idx in (1..=rotation.max_rotations).rev() {
            let candidate = rotated_audit_path(&path, idx);
            if candidate.is_file() {
                rotated_files.push(candidate);
            }
        }
        let saw_rotated = !rotated_files.is_empty();
        let mut files_to_load = rotated_files;
        if path.is_file() {
            files_to_load.push(path);
        }

        let mut last_ts = 0u64;
        // When rotated files exist, older archives beyond `max_rotations` may have been pruned;
        // anchor continuity at the first retained entry while still detecting any gap inside
        // the retained window. For unrotated journals, sequence continuity starts at 1.
        let mut expected_seq: Option<u64> = if saw_rotated { None } else { Some(1) };

        for file_path in files_to_load {
            if let Ok(file) = File::open(&file_path) {
                let reader = BufReader::new(file);
                for line in reader.lines() {
                    match line {
                        Ok(raw) if !raw.trim().is_empty() => {
                            match serde_json::from_str::<AuditEntry>(&raw) {
                                Ok(entry) => {
                                    if let Some(exp) = expected_seq
                                        && entry.seq != exp
                                    {
                                        inner.gaps.push(AuditGap {
                                            from_ms: last_ts,
                                            to_ms: entry.timestamp_ms,
                                            reason: format!(
                                                "sequence gap: expected {exp}, saw {}",
                                                entry.seq
                                            ),
                                        });
                                    }
                                    last_ts = entry.timestamp_ms;
                                    let next = entry.seq.saturating_add(1);
                                    expected_seq = Some(next);
                                    inner.next_seq = inner.next_seq.max(next);
                                    inner.entries.push(entry);
                                }
                                Err(_) => {
                                    inner.gaps.push(AuditGap {
                                        from_ms: last_ts,
                                        to_ms: now_ms(),
                                        reason: "corrupt JSONL line encountered on load"
                                            .to_string(),
                                    });
                                }
                            }
                        }
                        Ok(_) => {}
                        Err(e) => {
                            inner.gaps.push(AuditGap {
                                from_ms: last_ts,
                                to_ms: now_ms(),
                                reason: format!("read error on load: {e}"),
                            });
                        }
                    }
                }
            }
        }

        let current_file_bytes = inner
            .file_path
            .as_ref()
            .and_then(|p| std::fs::metadata(p).ok())
            .map(|m| m.len())
            .unwrap_or(0);
        let total_entries = inner.entries.len() as u64;

        Self {
            inner: Mutex::new(inner),
            current_file_bytes: AtomicU64::new(current_file_bytes),
            rotation_count: AtomicU64::new(0),
            total_entries: AtomicU64::new(total_entries),
        }
    }

    /// Returns a lock-free, read-only atomic snapshot of current audit file bytes,
    /// rotation count, and total recorded audit entries without blocking writers.
    pub fn metrics(&self) -> AuditMetrics {
        AuditMetrics {
            current_file_bytes: self.current_file_bytes.load(Ordering::Relaxed),
            rotation_count: self.rotation_count.load(Ordering::Relaxed),
            total_entries: self.total_entries.load(Ordering::Relaxed),
        }
    }

    /// Returns the active clamped rotation configuration for this journal.
    pub fn rotation_config(&self) -> AuditRotationConfig {
        self.inner.lock().expect("audit lock").rotation
    }

    /// Explicitly flushes/syncs the active JSONL audit file to disk if file-backed.
    pub fn flush(&self) {
        let guard = self.inner.lock().expect("audit lock");
        if let Some(path) = &guard.file_path
            && let Ok(f) = OpenOptions::new().write(true).open(path)
        {
            let _ = f.sync_data();
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record(
        &self,
        session_id: Option<Uuid>,
        device_id: impl Into<String>,
        actor: impl Into<String>,
        event_type: impl Into<String>,
        fence_epoch: u64,
        operation_id: Option<Uuid>,
        action_kind: Option<String>,
        payload_sha256: Option<String>,
        outcome_summary: impl Into<String>,
        is_mock: bool,
    ) -> AuditEntry {
        let mut guard = self.inner.lock().expect("audit lock");
        let seq = guard.next_seq;
        guard.next_seq += 1;
        let ts = now_ms();
        let entry = AuditEntry {
            seq,
            timestamp_ms: ts,
            session_id,
            device_id: device_id.into(),
            actor: actor.into(),
            event_type: event_type.into(),
            fence_epoch,
            operation_id,
            action_kind,
            payload_sha256,
            outcome_summary: outcome_summary.into(),
            is_mock,
        };

        if let Some(path) = guard.file_path.clone() {
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            match serde_json::to_string(&entry) {
                Ok(line) => {
                    let record_bytes = (line.len() + 1) as u64;
                    let current_bytes = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
                    let rotation = guard.rotation;
                    if current_bytes > 0
                        && current_bytes.saturating_add(record_bytes) > rotation.max_bytes
                    {
                        match rotate_jsonl_files(&path, rotation.max_rotations) {
                            Ok(()) => {
                                self.rotation_count.fetch_add(1, Ordering::Relaxed);
                                self.current_file_bytes.store(0, Ordering::Relaxed);
                            }
                            Err(e) => {
                                guard.gaps.push(AuditGap {
                                    from_ms: ts,
                                    to_ms: now_ms(),
                                    reason: format!("audit rotation failed: {e}"),
                                });
                            }
                        }
                    }

                    match OpenOptions::new().create(true).append(true).open(&path) {
                        Ok(mut f) => {
                            if let Err(e) = writeln!(f, "{line}").and_then(|()| f.flush()) {
                                guard.gaps.push(AuditGap {
                                    from_ms: ts,
                                    to_ms: now_ms(),
                                    reason: format!("audit persistence write failed: {e}"),
                                });
                            } else if let Ok(meta) = f.metadata() {
                                self.current_file_bytes.store(meta.len(), Ordering::Relaxed);
                            } else {
                                self.current_file_bytes
                                    .fetch_add(record_bytes, Ordering::Relaxed);
                            }
                        }
                        Err(e) => {
                            guard.gaps.push(AuditGap {
                                from_ms: ts,
                                to_ms: now_ms(),
                                reason: format!("audit persistence open failed: {e}"),
                            });
                        }
                    }
                }
                Err(e) => {
                    guard.gaps.push(AuditGap {
                        from_ms: ts,
                        to_ms: now_ms(),
                        reason: format!("audit serialization failed: {e}"),
                    });
                }
            }
        }

        guard.entries.push(entry.clone());
        self.total_entries.fetch_add(1, Ordering::Relaxed);
        entry
    }

    pub fn record_gap(&self, from_ms: u64, to_ms: u64, reason: impl Into<String>) {
        let mut guard = self.inner.lock().expect("audit lock");
        guard.gaps.push(AuditGap {
            from_ms,
            to_ms,
            reason: reason.into(),
        });
    }

    pub fn query(&self, session_id: Option<Uuid>, limit: Option<usize>) -> AuditReport {
        let guard = self.inner.lock().expect("audit lock");
        let mut filtered: Vec<AuditEntry> = guard
            .entries
            .iter()
            .filter(|e| session_id.is_none_or(|sid| e.session_id == Some(sid)))
            .cloned()
            .collect();
        let total_entries = filtered.len();
        if let Some(lim) = limit
            && filtered.len() > lim
        {
            filtered = filtered.split_off(filtered.len() - lim);
        }
        let gaps = guard.gaps.clone();
        AuditReport {
            entries: filtered,
            coverage_complete: gaps.is_empty(),
            gaps,
            total_entries,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::Action;

    #[test]
    fn jsonl_roundtrip_and_gap_accounting() {
        let dir = std::env::temp_dir().join(format!("mgo-audit-test-{}", Uuid::new_v4()));
        let path = dir.join("audit.jsonl");
        let j = AuditJournal::open_jsonl(&path);
        let sid = Uuid::new_v4();
        j.record(
            Some(sid),
            "mock-android-01",
            "ai",
            "ai_action",
            2,
            Some(Uuid::new_v4()),
            Some("tap".into()),
            Some("deadbeef".into()),
            "sent:confirmed",
            true,
        );
        let reloaded = AuditJournal::open_jsonl(&path);
        let rep = reloaded.query(Some(sid), None);
        assert_eq!(rep.total_entries, 1);
        assert!(rep.coverage_complete);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rotation_config_clamps_zero_invalid_and_absurd_values() {
        let default_cfg = AuditRotationConfig::default();
        assert_eq!(default_cfg.max_bytes, 16 * 1024 * 1024);
        assert_eq!(default_cfg.max_rotations, 3);

        let low = AuditRotationConfig::new(0, 0);
        assert_eq!(low.max_bytes, MIN_AUDIT_MAX_BYTES);
        assert_eq!(low.max_rotations, MIN_AUDIT_MAX_ROTATIONS);

        let high = AuditRotationConfig::new(u64::MAX, usize::MAX);
        assert_eq!(high.max_bytes, MAX_AUDIT_MAX_BYTES);
        assert_eq!(high.max_rotations, MAX_AUDIT_MAX_ROTATIONS);

        let from_env_valid = AuditRotationConfig::from_env_values(Some("512"), Some("2"));
        assert_eq!(from_env_valid.max_bytes, 512);
        assert_eq!(from_env_valid.max_rotations, 2);

        let from_env_clamped = AuditRotationConfig::from_env_values(Some("0"), Some("999999"));
        assert_eq!(from_env_clamped.max_bytes, MIN_AUDIT_MAX_BYTES);
        assert_eq!(from_env_clamped.max_rotations, MAX_AUDIT_MAX_ROTATIONS);

        let from_env_garbage = AuditRotationConfig::from_env_values(Some("not-a-num"), Some("-5"));
        assert_eq!(from_env_garbage, default_cfg);
    }

    #[test]
    fn size_based_rotation_bounds_files_preserves_valid_jsonl_and_redaction() {
        let dir = std::env::temp_dir().join(format!("mgo-audit-rotate-{}", Uuid::new_v4()));
        let path = dir.join("audit.jsonl");
        let cfg = AuditRotationConfig::new(512, 2);
        let j = AuditJournal::open_jsonl_with_rotation(&path, cfg);
        assert_eq!(j.rotation_config(), cfg);

        let sid = Uuid::new_v4();
        let secret_text = "SUPER_SECRET_PASSWORD_DO_NOT_LEAK_42";
        let secret_action = Action::Text {
            text: secret_text.to_string(),
        };
        let expected_hash = secret_action.payload_sha256();

        // Write enough entries (~220 bytes each) to trigger multiple rotations beyond `max_rotations = 2`.
        let total_written = 15u64;
        for i in 0..total_written {
            let entry = j.record(
                Some(sid),
                "mock-android-01",
                "ai",
                "ai_action",
                i + 1,
                Some(Uuid::new_v4()),
                Some(secret_action.kind_name().to_string()),
                Some(expected_hash.clone()),
                format!("sent:confirmed:{i}"),
                true,
            );
            assert_eq!(entry.seq, i + 1);
        }
        j.flush();

        let m = j.metrics();
        assert_eq!(m.total_entries, total_written);
        assert!(
            m.rotation_count >= 2,
            "expected multiple rotations tracked atomically, got {}",
            m.rotation_count
        );
        let active_len = std::fs::metadata(&path).expect("active file meta").len();
        assert_eq!(m.current_file_bytes, active_len);

        // Must retain active file + at most `max_rotations` (`.1` and `.2`), NEVER `.3`.
        assert!(path.is_file(), "active audit.jsonl must exist");
        assert!(
            rotated_audit_path(&path, 1).is_file(),
            "audit.jsonl.1 must exist after rotation"
        );
        assert!(
            rotated_audit_path(&path, 2).is_file(),
            "audit.jsonl.2 must exist after multiple rotations"
        );
        assert!(
            !rotated_audit_path(&path, 3).exists(),
            "audit.jsonl.3 must NEVER exist when max_rotations=2"
        );

        // Verify every file is bounded by `max_bytes`, contains valid JSONL `AuditEntry` lines,
        // has strictly contiguous sequences across `.2 -> .1 -> active`, ends with the latest record,
        // and NEVER leaks the raw secret text.
        let ordered_files = [
            rotated_audit_path(&path, 2),
            rotated_audit_path(&path, 1),
            path.clone(),
        ];
        let mut parsed_entries = Vec::new();
        for fpath in &ordered_files {
            let bytes = std::fs::read(fpath).expect("read audit file");
            assert!(
                (bytes.len() as u64) <= cfg.max_bytes,
                "{} size {} exceeded cap {}",
                fpath.display(),
                bytes.len(),
                cfg.max_bytes
            );
            let content = String::from_utf8(bytes).expect("utf-8 jsonl");
            assert!(
                !content.contains(secret_text),
                "raw secret text leaked into {}",
                fpath.display()
            );
            assert!(
                content.contains(&expected_hash),
                "redacted payload sha256 missing in {}",
                fpath.display()
            );
            for line in content.lines() {
                let entry: AuditEntry =
                    serde_json::from_str(line).expect("each line must be valid AuditEntry JSONL");
                parsed_entries.push(entry);
            }
        }

        assert!(
            !parsed_entries.is_empty(),
            "retained rotated files must contain entries"
        );
        assert_eq!(
            parsed_entries.last().unwrap().seq,
            total_written,
            "current/latest record must never be lost during rotation"
        );
        for pair in parsed_entries.windows(2) {
            assert_eq!(
                pair[1].seq,
                pair[0].seq + 1,
                "retained sequences across rotated files must remain strictly contiguous"
            );
        }

        // Reloading the rotated journal restores the retained contiguous history with zero gaps
        // and continues numbering cleanly from `total_written + 1`.
        let reloaded = AuditJournal::open_jsonl_with_rotation(&path, cfg);
        let rep = reloaded.query(Some(sid), None);
        assert!(
            rep.coverage_complete,
            "reloaded rotated journal should have no corrupt gaps: {:?}",
            rep.gaps
        );
        assert_eq!(rep.total_entries, parsed_entries.len());
        let next = reloaded.record(
            Some(sid),
            "mock-android-01",
            "system",
            "daemon_shutdown",
            0,
            None,
            None,
            None,
            "shutdown_complete",
            true,
        );
        assert_eq!(next.seq, total_written + 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn oversized_single_record_is_never_lost_and_rotates_on_next_append() {
        let dir = std::env::temp_dir().join(format!("mgo-audit-oversize-{}", Uuid::new_v4()));
        let path = dir.join("audit.jsonl");
        let cfg = AuditRotationConfig::new(MIN_AUDIT_MAX_BYTES, 1);
        let j = AuditJournal::open_jsonl_with_rotation(&path, cfg);

        let long_summary = "x".repeat(320);
        let e1 = j.record(
            None,
            "mock-android-01",
            "system",
            "large_event",
            1,
            None,
            None,
            None,
            long_summary,
            true,
        );
        assert_eq!(e1.seq, 1);
        assert!(path.is_file());
        assert!(!rotated_audit_path(&path, 1).exists());

        let e2 = j.record(
            None,
            "mock-android-01",
            "system",
            "followup",
            2,
            None,
            None,
            None,
            "ok",
            true,
        );
        assert_eq!(e2.seq, 2);
        assert!(rotated_audit_path(&path, 1).is_file());

        let reloaded = AuditJournal::open_jsonl_with_rotation(&path, cfg);
        let rep = reloaded.query(None, None);
        assert_eq!(rep.total_entries, 2);
        assert!(rep.coverage_complete);
        assert_eq!(rep.entries[0].seq, 1);
        assert_eq!(rep.entries[1].seq, 2);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
