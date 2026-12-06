use crate::{
    authority::AuthorityError,
    model::{LifecycleEvent, LocalSessionState},
    native::NativeBridge,
    recovery::{RecoveryReport, recover_after_process_death},
    runtime::EmbeddedRuntime,
};

/// Lifecycle notifications always fence first and never restore stale state.
pub fn apply_lifecycle(
    runtime: &mut EmbeddedRuntime,
    target_id: &str,
    event: LifecycleEvent,
    native: &dyn NativeBridge,
) -> Result<(), String> {
    runtime
        .lifecycle(target_id, event, native)
        .map_err(|error| format!("{error:?}"))?;
    Ok(())
}

pub fn restart(
    runtime: &mut EmbeddedRuntime,
    native: &dyn NativeBridge,
) -> Result<RecoveryReport, AuthorityError> {
    let report = recover_after_process_death(runtime.authority_mut(), native)?;
    debug_assert_eq!(report.restored_leases, 0);
    debug_assert_eq!(report.restored_queues, 0);
    debug_assert_eq!(report.restored_approvals, 0);
    Ok(report)
}

pub fn is_fenced(state: LocalSessionState) -> bool {
    matches!(
        state,
        LocalSessionState::Fenced
            | LocalSessionState::Suspended
            | LocalSessionState::Backgrounded
            | LocalSessionState::Lost
            | LocalSessionState::ProcessDied
            | LocalSessionState::PermissionRevoked
    )
}
