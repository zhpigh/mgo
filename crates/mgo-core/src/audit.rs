use crate::domain::now_ms;
use serde::{Deserialize, Serialize};
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use uuid::Uuid;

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

#[derive(Debug, Default)]
struct AuditInner {
    next_seq: u64,
    entries: Vec<AuditEntry>,
    gaps: Vec<AuditGap>,
    file_path: Option<PathBuf>,
}

/// Append-only JSONL audit journal with explicit coverage/gap accounting.
#[derive(Debug)]
pub struct AuditJournal {
    inner: Mutex<AuditInner>,
}

impl AuditJournal {
    pub fn in_memory() -> Self {
        Self {
            inner: Mutex::new(AuditInner {
                next_seq: 1,
                entries: Vec::new(),
                gaps: Vec::new(),
                file_path: None,
            }),
        }
    }

    pub fn open_jsonl(path: impl AsRef<Path>) -> Self {
        let path = path.as_ref().to_path_buf();
        let mut inner = AuditInner {
            next_seq: 1,
            entries: Vec::new(),
            gaps: Vec::new(),
            file_path: Some(path.clone()),
        };

        if let Ok(file) = File::open(&path) {
            let reader = BufReader::new(file);
            let mut last_ts = 0u64;
            let mut expected_seq = 1u64;
            for line in reader.lines() {
                match line {
                    Ok(raw) if !raw.trim().is_empty() => {
                        match serde_json::from_str::<AuditEntry>(&raw) {
                            Ok(entry) => {
                                if entry.seq != expected_seq {
                                    inner.gaps.push(AuditGap {
                                        from_ms: last_ts,
                                        to_ms: entry.timestamp_ms,
                                        reason: format!(
                                            "sequence gap: expected {expected_seq}, saw {}",
                                            entry.seq
                                        ),
                                    });
                                }
                                last_ts = entry.timestamp_ms;
                                expected_seq = entry.seq + 1;
                                inner.next_seq = inner.next_seq.max(expected_seq);
                                inner.entries.push(entry);
                            }
                            Err(_) => {
                                inner.gaps.push(AuditGap {
                                    from_ms: last_ts,
                                    to_ms: now_ms(),
                                    reason: "corrupt JSONL line encountered on load".to_string(),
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

        Self {
            inner: Mutex::new(inner),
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
            match OpenOptions::new().create(true).append(true).open(&path) {
                Ok(mut f) => {
                    if let Ok(line) = serde_json::to_string(&entry)
                        && let Err(e) = writeln!(f, "{line}")
                    {
                        guard.gaps.push(AuditGap {
                            from_ms: ts,
                            to_ms: now_ms(),
                            reason: format!("audit persistence write failed: {e}"),
                        });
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

        guard.entries.push(entry.clone());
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
}
