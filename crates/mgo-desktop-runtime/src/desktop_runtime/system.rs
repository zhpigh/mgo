//! Additive production-shaped clock and audit sink for the desktop daemon.
//!
//! Neither type grants authority. They only supply the two host-side services
//! the desktop authority runtime already requires. Both are deliberately
//! in-memory: the Phase 1 desktop store is non-durable, and the audit sink is a
//! bounded observability buffer, not a second authority ledger.

use std::{
    collections::VecDeque,
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

use mgo_core::phase1::{
    audit::AuditRecord,
    error::ErrorCode,
    identity::{MonotonicMillis, TimestampMs},
};

use super::model::DesktopAuditSink;
use super::runtime::DesktopClock;

/// Upper bound on retained audit records. Older records are dropped; the
/// authority store's audit high-water mark is not affected.
pub const MAX_IN_MEMORY_AUDIT_RECORDS: usize = 4096;

/// Wall-clock-backed desktop clock.
///
/// `wall_at` is the Unix epoch in milliseconds. `monotonic_at` is a
/// process-local non-decreasing value derived from the same source, clamped so
/// that a backwards wall-clock adjustment cannot move it backwards within this
/// process. It is **not** a boot-relative monotonic clock: a durable store must
/// not rely on it across restarts. The Phase 1 desktop store is in-memory, so
/// this limitation is recorded in `capabilities` and the evidence file.
#[derive(Debug, Default)]
pub struct SystemDesktopClock {
    last_monotonic: Mutex<u64>,
}

impl SystemDesktopClock {
    pub fn new() -> Self {
        Self::default()
    }

    fn now_ms() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX))
            .unwrap_or(0)
    }
}

impl DesktopClock for SystemDesktopClock {
    fn wall_at(&self) -> TimestampMs {
        TimestampMs(Self::now_ms())
    }

    fn monotonic_at(&self) -> MonotonicMillis {
        let now = Self::now_ms();
        let mut last = self
            .last_monotonic
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if now > *last {
            *last = now;
        }
        MonotonicMillis(*last)
    }
}

/// Bounded, in-memory, redacted-by-construction audit buffer.
///
/// The desktop authority runtime validates and appends records; this sink never
/// synthesises one. The buffer is intentionally not durable.
#[derive(Debug, Default)]
pub struct MemoryDesktopAuditSink {
    records: Mutex<VecDeque<AuditRecord>>,
}

impl MemoryDesktopAuditSink {
    pub fn new() -> Self {
        Self::default()
    }

    /// Most recent `limit` records, in append order. `limit` is clamped to the
    /// buffer bound.
    pub fn snapshot(&self, limit: usize) -> Vec<AuditRecord> {
        let records = self
            .records
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let take = limit.min(records.len()).min(MAX_IN_MEMORY_AUDIT_RECORDS);
        records
            .iter()
            .skip(records.len().saturating_sub(take))
            .cloned()
            .collect()
    }

    pub fn len(&self) -> usize {
        self.records
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl DesktopAuditSink for MemoryDesktopAuditSink {
    fn append(&self, record: AuditRecord) -> Result<(), ErrorCode> {
        let mut records = self
            .records
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if records.len() >= MAX_IN_MEMORY_AUDIT_RECORDS {
            records.pop_front();
        }
        records.push_back(record);
        Ok(())
    }
}
