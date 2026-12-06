use mgo_core::phase1::identity::{MonotonicMillis, OperationId, TimestampMs};

use crate::{
    authority::{AuthorityError, PhoneResidentAuthority},
    model::{LifecycleEvent, LocalActor, LocalTarget, OperationStatus},
    native::NativeBridge,
};

/// Embedded API used by a host app shell. It exposes only authority-mediated
/// commands; there is no native bypass, direct queue mutation, or peer authority.
pub struct EmbeddedRuntime {
    authority: PhoneResidentAuthority,
}

impl EmbeddedRuntime {
    pub fn new(targets: Vec<LocalTarget>) -> Self {
        Self {
            authority: PhoneResidentAuthority::new(targets),
        }
    }

    pub fn from_authority(authority: PhoneResidentAuthority) -> Self {
        Self { authority }
    }

    pub fn authority(&self) -> &PhoneResidentAuthority {
        &self.authority
    }

    pub(crate) fn authority_mut(&mut self) -> &mut PhoneResidentAuthority {
        &mut self.authority
    }

    #[cfg(test)]
    pub(crate) fn advance_ms(&mut self, delta: u64) {
        self.authority.advance_ms(delta);
    }

    pub fn discover(&self) -> Vec<LocalTarget> {
        self.authority.discover()
    }

    pub fn open_session(
        &mut self,
        target_id: &str,
        actor: LocalActor,
        ttl_ms: u64,
    ) -> Result<String, AuthorityError> {
        let expires = MonotonicMillis(self.authority.now().0.saturating_add(ttl_ms));
        self.authority.open_session(target_id, actor, expires)
    }

    pub fn submit(
        &mut self,
        target_id: &str,
        actor: LocalActor,
        operation_id: OperationId,
        timeout_ms: u64,
    ) -> Result<(), AuthorityError> {
        self.submit_with_payload(target_id, actor, operation_id, timeout_ms, String::new())
    }

    /// Submit an operation with the opaque action payload the native seam will
    /// receive at dispatch time.
    pub fn submit_with_payload(
        &mut self,
        target_id: &str,
        actor: LocalActor,
        operation_id: OperationId,
        timeout_ms: u64,
        payload: String,
    ) -> Result<(), AuthorityError> {
        let deadline = MonotonicMillis(self.authority.now().0.saturating_add(timeout_ms));
        self.authority
            .submit_with_payload(target_id, actor, operation_id, deadline, payload)
    }

    pub fn execute(
        &mut self,
        native: &dyn NativeBridge,
        target_id: &str,
        operation_id: &OperationId,
    ) -> Result<OperationStatus, AuthorityError> {
        self.authority
            .execute_serialized(native, target_id, operation_id)
    }

    /// The host shell may request consent UX, but the authority derives the
    /// requester from the active lease rather than trusting a shell assertion.
    pub fn request_consent(
        &mut self,
        target_id: &str,
        operation_id: OperationId,
        action_digest: String,
        ttl_ms: u64,
    ) -> Result<String, AuthorityError> {
        let expires = TimestampMs(self.authority.now().0.saturating_add(ttl_ms));
        self.authority.request_approval_for_active_lease(
            target_id,
            operation_id,
            action_digest,
            expires,
        )
    }

    pub fn approve_and_consume(
        &mut self,
        approval_id: &str,
        approver: &LocalActor,
        operation_id: &OperationId,
        action_digest: &str,
    ) -> Result<(), AuthorityError> {
        self.authority
            .approve_and_consume(approval_id, approver, operation_id, action_digest)
    }

    pub fn request_cancellation(
        &mut self,
        target_id: &str,
        operation_id: &OperationId,
    ) -> Result<(), AuthorityError> {
        self.authority.request_cancellation(target_id, operation_id)
    }

    pub fn request_native_cancellation(
        &mut self,
        native: &dyn NativeBridge,
        target_id: &str,
        operation_id: &OperationId,
    ) -> Result<(), AuthorityError> {
        self.authority
            .request_native_cancellation(native, target_id, operation_id)
    }

    pub fn report_cancellation(
        &mut self,
        target_id: &str,
        operation_id: &OperationId,
    ) -> Result<(), AuthorityError> {
        self.authority.report_cancellation(target_id, operation_id)
    }

    pub fn emergency_fence(
        &mut self,
        target_id: &str,
        native: &dyn NativeBridge,
    ) -> Result<(), AuthorityError> {
        self.authority.emergency_fence(target_id, native)
    }

    pub fn begin_human_takeover(
        &mut self,
        target_id: &str,
        local_human: &LocalActor,
        native: &dyn NativeBridge,
    ) -> Result<(), AuthorityError> {
        self.authority
            .begin_human_takeover(target_id, local_human, native)
    }

    pub fn lifecycle(
        &mut self,
        target_id: &str,
        event: LifecycleEvent,
        native: &dyn NativeBridge,
    ) -> Result<(), AuthorityError> {
        self.authority.lifecycle(target_id, event, native)
    }

    pub fn watchdog(&mut self, native: &dyn NativeBridge) -> Result<(), AuthorityError> {
        self.authority.watchdog(native)
    }
}
