use mgo_core::phase1::identity::TimestampMs;

use crate::{
    authority::{AuthorityError, PhoneResidentAuthority},
    model::OperationStatus,
    native::NativeBridge,
};

/// Restart recovery never revives an old lease, queue, frame subscription, or
/// approval. Dispatched work without durable terminal evidence becomes unknown;
/// queued work is terminally fenced as not dispatched.
pub fn recover_after_process_death(
    authority: &mut PhoneResidentAuthority,
    native: &dyn NativeBridge,
) -> Result<RecoveryReport, AuthorityError> {
    let (pending_operations, held_input_released, cancellation_failed) =
        authority.recover_after_process_death(native)?;
    Ok(RecoveryReport {
        restored_leases: 0,
        restored_queues: 0,
        restored_approvals: 0,
        held_input_released,
        cancellation_failed,
        pending_operations,
        fenced_at: TimestampMs(authority.now().0),
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryReport {
    pub restored_leases: usize,
    pub restored_queues: usize,
    pub restored_approvals: usize,
    pub held_input_released: bool,
    pub cancellation_failed: bool,
    pub pending_operations: Vec<OperationStatus>,
    pub fenced_at: TimestampMs,
}
