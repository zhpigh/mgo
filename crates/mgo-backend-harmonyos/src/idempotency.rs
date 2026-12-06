//! Adapter hooks into the frozen WP1 durable idempotency authority.
//!
//! Storage, retention, authentication, and crash reconciliation remain owned by
//! the existing claim/authority runtime. This port only translates HarmonyOS
//! request metadata and refuses to dispatch when the durable reservation is not
//! available; it never falls back to a process-local "durable" record.

use mgo_core::phase1::{
    AuthorityScopedIdempotencyAuthority, IdempotencyAuthorityError, IdempotencyReservationRequest,
    TargetIdempotencyReserveOutcome,
};

/// Narrow adapter-side view of the existing WP1 target-general ledger port.
/// Production supplies the authority runtime; deterministic tests may use a
/// scripted implementation, but that fixture is not a durable ledger.
pub trait HarmonyIdempotencyPort: Send + Sync {
    fn reserve_target(
        &self,
        request: &IdempotencyReservationRequest,
        observed_at: mgo_core::phase1::TimestampMs,
    ) -> Result<TargetIdempotencyReserveOutcome, IdempotencyAuthorityError>;
}

/// Delegates to the existing WP1 authority; no second ledger or retention policy.
pub struct Wp1IdempotencyPort<A> {
    authority: A,
}

impl<A> Wp1IdempotencyPort<A> {
    pub fn new(authority: A) -> Self {
        Self { authority }
    }
}

impl<A: AuthorityScopedIdempotencyAuthority> HarmonyIdempotencyPort for Wp1IdempotencyPort<A> {
    fn reserve_target(
        &self,
        request: &IdempotencyReservationRequest,
        observed_at: mgo_core::phase1::TimestampMs,
    ) -> Result<TargetIdempotencyReserveOutcome, IdempotencyAuthorityError> {
        self.authority.reserve(request, observed_at)
    }
}

/// Result of asking the authoritative ledger to reserve an operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReservationDisposition {
    Dispatch,
    DuplicateInProgress,
    DuplicateTerminal,
    Conflict,
}

pub fn target_disposition(outcome: TargetIdempotencyReserveOutcome) -> ReservationDisposition {
    match outcome {
        TargetIdempotencyReserveOutcome::Reserved { .. } => ReservationDisposition::Dispatch,
        TargetIdempotencyReserveOutcome::DuplicateInProgress { .. } => {
            ReservationDisposition::DuplicateInProgress
        }
        TargetIdempotencyReserveOutcome::DuplicateTerminal { .. } => {
            ReservationDisposition::DuplicateTerminal
        }
        TargetIdempotencyReserveOutcome::Conflict { .. } => ReservationDisposition::Conflict,
    }
}
