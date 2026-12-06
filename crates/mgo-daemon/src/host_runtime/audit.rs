//! Separate, correlated audit and crash-durable fence journal boundaries.

use std::sync::{Arc, Mutex};

use mgo_core::{
    peer_ports::{PeerAuditContext, PeerAuditHook, PeerBridgeOperation},
    phase1::{
        audit::{
            AuditActor, AuditEvent, AuditHealth, AuditRecord, AuditSinkState, FenceAuditTransition,
            FenceJournalRecord, FenceJournalState, audit_admission,
        },
        error::{ContractError, ErrorCode},
        identity::{AuditEventId, CredentialId, EventSequence, GrantId, TimestampMs},
    },
};

pub trait AuditSink: Send + Sync {
    fn append(&self, record: AuditRecord) -> Result<(), ErrorCode>;
    fn health(&self) -> AuditSinkState;
}

pub trait FenceJournal: Send + Sync {
    fn append(&self, record: FenceJournalRecord) -> Result<(), ErrorCode>;
    fn health(&self) -> FenceJournalState;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditContext {
    pub actor: AuditActor,
    pub device_id: Option<mgo_core::phase1::identity::DeviceId>,
    pub session_id: Option<mgo_core::phase1::identity::SessionId>,
    pub claim_id: Option<mgo_core::phase1::identity::ClaimId>,
    pub claim_epoch: Option<mgo_core::phase1::identity::ClaimEpoch>,
    pub fence_epoch: Option<mgo_core::phase1::identity::FenceEpoch>,
    pub operation_id: Option<mgo_core::phase1::identity::OperationId>,
}

/// One human-grant revocation audit obligation created by a fence. Keeping it
/// with the durable fence evidence prevents a crash from losing the audit trail
/// for a grant that became unusable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingHumanGrantAudit {
    pub context: AuditContext,
    pub grant_id: GrantId,
    pub credential_id: CredentialId,
}

/// Crash-durable evidence for a fence whose reserved journal write or
/// correlated main-audit event has not yet completed. It is retained in the
/// claim ledger so a fresh process cannot silently forget a partial fence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingFenceEvidence {
    /// `Some` until the reserved crash-durable journal write succeeds.
    pub journal: Option<FenceJournalRecord>,
    /// The correlated main-audit transition reports the actual journal result.
    pub transition: FenceAuditTransition,
    pub context: AuditContext,
    pub occurred_at: TimestampMs,
    /// Grant revocations are audited before this evidence can be cleared.
    pub human_grants: Vec<PendingHumanGrantAudit>,
    /// Durable proof that the correlated main-audit fence event and every grant
    /// revocation obligation were appended before the evidence was removed.
    pub correlated_audit_recorded: bool,
}

/// Durable append cursors restored by a production sink after restart.
///
/// Values are the last durably appended sequence/event numbers. A sink must
/// persist and return these atomically with its append; otherwise a restart can
/// reuse an audit identity. Zero denotes an empty sink.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AuditCursor {
    pub main_sequence: u64,
    pub journal_sequence: u64,
    pub event_id: u64,
}

#[derive(Debug)]
struct AuditCounters {
    sequence: u64,
    journal_sequence: u64,
    event_id: u64,
}

pub struct AuditService<A: AuditSink, J: FenceJournal> {
    main: Arc<A>,
    journal: Arc<J>,
    /// Serializes identity allocation with append order and makes overflow
    /// fail closed instead of wrapping a monotonic audit sequence.
    counters: Mutex<AuditCounters>,
}

impl<A: AuditSink, J: FenceJournal> AuditService<A, J> {
    pub fn new(main: Arc<A>, journal: Arc<J>) -> Self {
        Self::with_cursor(main, journal, AuditCursor::default())
    }

    pub fn with_cursor(main: Arc<A>, journal: Arc<J>, cursor: AuditCursor) -> Self {
        Self {
            main,
            journal,
            counters: Mutex::new(AuditCounters {
                sequence: cursor.main_sequence,
                journal_sequence: cursor.journal_sequence,
                event_id: cursor.event_id,
            }),
        }
    }

    pub fn health(&self) -> AuditHealth {
        let main_sink = self.main.health();
        let fence_journal = self.journal.health();
        let normal_mutation_admission = main_sink == AuditSinkState::Available;
        let emergency_fence_available = matches!(
            fence_journal,
            FenceJournalState::Available | FenceJournalState::NearCapacity
        );
        AuditHealth {
            main_sink,
            fence_journal,
            normal_mutation_admission,
            emergency_fence_available,
        }
    }

    pub fn admission(
        &self,
        mutating: bool,
        emergency: bool,
    ) -> mgo_core::phase1::audit::AuditAdmission {
        audit_admission(mutating, emergency, self.health())
    }

    pub fn record(
        &self,
        context: AuditContext,
        event: AuditEvent,
        at: TimestampMs,
    ) -> Result<AuditRecord, ErrorCode> {
        let mut counters = self.counters.lock().unwrap();
        let sequence = counters
            .sequence
            .checked_add(1)
            .ok_or(ErrorCode::InternalError)?;
        let event_sequence = counters
            .event_id
            .checked_add(1)
            .ok_or(ErrorCode::InternalError)?;
        let event_id = AuditEventId::new(format!("audit-{event_sequence}"))
            .map_err(|_| ErrorCode::InternalError)?;
        counters.sequence = sequence;
        counters.event_id = event_sequence;
        let record = AuditRecord {
            schema_version: mgo_core::phase1::version::SchemaVersion::AUDIT_V1,
            event_id,
            sequence: EventSequence::new(sequence),
            occurred_at: at,
            actor: context.actor,
            device_id: context.device_id,
            session_id: context.session_id,
            claim_id: context.claim_id,
            claim_epoch: context.claim_epoch,
            fence_epoch: context.fence_epoch,
            operation_id: context.operation_id,
            target_id: None,
            target_lineage_id: None,
            authority_scope: None,
            pairing_id: None,
            origin_peer_id: None,
            remote_principal_id: None,
            phone_app_id: None,
            paired_computer_peer_id: None,
            phone_app_runtime_evidence: None,
            human_confirmation: None,
            request_id: None,
            correlation_id: None,
            event,
        };
        record.validate().map_err(|_| ErrorCode::InternalError)?;
        self.main.append(record.clone())?;
        Ok(record)
    }

    pub fn record_fence_journal(
        &self,
        mut record: FenceJournalRecord,
    ) -> Result<FenceJournalRecord, ErrorCode> {
        let mut counters = self.counters.lock().unwrap();
        let sequence = counters
            .journal_sequence
            .checked_add(1)
            .ok_or(ErrorCode::InternalError)?;
        counters.journal_sequence = sequence;
        record.journal_sequence = EventSequence::new(sequence);
        record.validate().map_err(|_| ErrorCode::InternalError)?;
        self.journal.append(record.clone())?;
        Ok(record)
    }
}

// Snapshot methods are deliberately separate from the write traits so a
// production sink cannot accidentally expose mutable audit history.
pub trait AuditSnapshot: Send + Sync {
    fn snapshot(&self) -> Vec<AuditRecord>;
}

pub trait FenceJournalSnapshot: Send + Sync {
    fn snapshot(&self) -> Vec<FenceJournalRecord>;
}

impl<A: AuditSink + AuditSnapshot, J: FenceJournal + FenceJournalSnapshot> AuditService<A, J> {
    pub fn records(&self) -> Vec<AuditRecord> {
        AuditSnapshot::snapshot(&*self.main)
    }

    pub fn fences(&self) -> Vec<FenceJournalRecord> {
        FenceJournalSnapshot::snapshot(&*self.journal)
    }
}

pub fn validate_record(record: &AuditRecord) -> Result<(), ContractError> {
    record.validate()
}

#[derive(Default)]
pub struct CountingAuditHook {
    records: Mutex<Vec<(PeerBridgeOperation, PeerAuditContext, TimestampMs)>>,
}

impl PeerAuditHook for CountingAuditHook {
    fn record(&self, operation: PeerBridgeOperation, context: &PeerAuditContext, at: TimestampMs) {
        self.records
            .lock()
            .unwrap()
            .push((operation, context.clone(), at));
    }
}

impl CountingAuditHook {
    pub fn records(&self) -> Vec<(PeerBridgeOperation, PeerAuditContext, TimestampMs)> {
        self.records.lock().unwrap().clone()
    }
}
