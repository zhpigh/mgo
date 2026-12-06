use mgo_core::phase1::{
    identity::{MonotonicMillis, OperationId},
    version::ProtocolVersion,
};

use crate::{
    model::{ActorClass, HostAppIdentity, LifecycleEvent, LocalActor},
    native::NativeBridge,
    runtime::EmbeddedRuntime,
};

/// Host-app shell responsibilities: identity, lifecycle notifications, consent
/// UX, app-owned commands, and app-owned visible state. The shell never owns
/// sessions, claims, leases, fences, queues, or human grants.
pub struct HostAppContract<'a> {
    pub identity: HostAppIdentity,
    pub runtime_api_version: ProtocolVersion,
    pub authenticator: &'a dyn LocalIpcAuthenticator,
}

/// Authenticated local IPC boundary. Implementations must derive actor class
/// from OS/broker evidence; callers never supply `ActorClass` directly.
pub trait LocalIpcAuthenticator: Send + Sync {
    fn authenticate_app_caller(
        &self,
        app_id: &str,
        installation_id: &str,
        actor_id: &str,
    ) -> Result<LocalActor, String>;

    fn authenticate_local_human(&self, actor_id: &str) -> Result<LocalActor, String>;
}

/// Deterministic stand-in for the platform OS/broker authenticator.
#[derive(Debug)]
pub struct MockLocalIpcAuthenticator {
    pub expected_installation_id: String,
}

impl MockLocalIpcAuthenticator {
    pub fn new(expected_installation_id: impl Into<String>) -> Self {
        Self {
            expected_installation_id: expected_installation_id.into(),
        }
    }
}

impl LocalIpcAuthenticator for MockLocalIpcAuthenticator {
    fn authenticate_app_caller(
        &self,
        app_id: &str,
        installation_id: &str,
        actor_id: &str,
    ) -> Result<LocalActor, String> {
        if app_id.is_empty()
            || actor_id.is_empty()
            || installation_id != self.expected_installation_id
        {
            return Err("unauthenticated_local_ipc".into());
        }
        Ok(LocalActor::new(
            format!("{app_id}:{actor_id}"),
            ActorClass::HostApp,
        ))
    }

    fn authenticate_local_human(&self, actor_id: &str) -> Result<LocalActor, String> {
        if actor_id.is_empty() {
            return Err("unauthenticated_local_human".into());
        }
        Ok(LocalActor::new(
            format!("human:{actor_id}"),
            ActorClass::LocalHuman,
        ))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostCommand {
    Discover,
    OpenSession {
        target_id: String,
        ttl_ms: u64,
    },
    Submit {
        target_id: String,
        operation_id: OperationId,
        timeout_ms: u64,
    },
    RequestConsent {
        target_id: String,
        operation_id: OperationId,
        action_digest: String,
        ttl_ms: u64,
    },
    EmergencyFence {
        target_id: String,
    },
    LifecycleSuspended {
        target_id: String,
    },
    LifecycleBackgrounded {
        target_id: String,
    },
    PermissionRevoked {
        target_id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostAppState {
    LoggedOut,
    Ready,
    ConsentRequired { approval_id: String },
    Fenced,
}

impl<'a> HostAppContract<'a> {
    pub fn new(
        identity: HostAppIdentity,
        runtime_api_version: ProtocolVersion,
        authenticator: &'a dyn LocalIpcAuthenticator,
    ) -> Self {
        Self {
            identity,
            runtime_api_version,
            authenticator,
        }
    }

    pub fn authenticate_local_actor(&self, actor_id: &str) -> Result<LocalActor, String> {
        self.authenticator.authenticate_app_caller(
            &self.identity.app_id,
            &self.identity.installation_id,
            actor_id,
        )
    }

    pub fn authenticate_local_human(&self, actor_id: &str) -> Result<LocalActor, String> {
        self.authenticator.authenticate_local_human(actor_id)
    }

    pub fn open_session(
        &self,
        runtime: &mut EmbeddedRuntime,
        target_id: &str,
        actor_id: &str,
        ttl_ms: u64,
    ) -> Result<String, String> {
        let actor = self.authenticate_local_actor(actor_id)?;
        runtime
            .open_session(target_id, actor, ttl_ms)
            .map_err(|error| format!("{error:?}"))
    }

    pub fn submit(
        &self,
        runtime: &mut EmbeddedRuntime,
        target_id: &str,
        actor_id: &str,
        operation_id: OperationId,
        timeout_ms: u64,
    ) -> Result<(), String> {
        let actor = self.authenticate_local_actor(actor_id)?;
        runtime
            .submit(target_id, actor, operation_id, timeout_ms)
            .map_err(|error| format!("{error:?}"))
    }

    /// Ask the authority to create consent UX for the current automation lease.
    /// The host shell does not get to assert the requester's actor class.
    pub fn request_consent(
        &self,
        runtime: &mut EmbeddedRuntime,
        target_id: &str,
        operation_id: OperationId,
        action_digest: String,
        ttl_ms: u64,
    ) -> Result<String, String> {
        runtime
            .request_consent(target_id, operation_id, action_digest, ttl_ms)
            .map_err(|error| format!("{error:?}"))
    }

    pub fn confirm_consent(
        &self,
        runtime: &mut EmbeddedRuntime,
        approval_id: &str,
        approver_actor_id: &str,
        operation_id: &OperationId,
        action_digest: &str,
    ) -> Result<(), String> {
        let approver = self.authenticate_local_human(approver_actor_id)?;
        runtime
            .approve_and_consume(approval_id, &approver, operation_id, action_digest)
            .map_err(|error| format!("{error:?}"))
    }

    pub fn request_cancellation(
        &self,
        runtime: &mut EmbeddedRuntime,
        target_id: &str,
        operation_id: &OperationId,
    ) -> Result<(), String> {
        runtime
            .request_cancellation(target_id, operation_id)
            .map_err(|error| format!("{error:?}"))
    }

    pub fn report_cancellation(
        &self,
        runtime: &mut EmbeddedRuntime,
        target_id: &str,
        operation_id: &OperationId,
    ) -> Result<(), String> {
        runtime
            .report_cancellation(target_id, operation_id)
            .map_err(|error| format!("{error:?}"))
    }

    pub fn emergency_fence(
        &self,
        runtime: &mut EmbeddedRuntime,
        native: &dyn NativeBridge,
        target_id: &str,
    ) -> Result<(), String> {
        runtime
            .emergency_fence(target_id, native)
            .map_err(|error| format!("{error:?}"))
    }

    pub fn begin_human_takeover(
        &self,
        runtime: &mut EmbeddedRuntime,
        native: &dyn NativeBridge,
        target_id: &str,
        local_human_actor_id: &str,
    ) -> Result<(), String> {
        let local_human = self.authenticate_local_human(local_human_actor_id)?;
        runtime
            .begin_human_takeover(target_id, &local_human, native)
            .map_err(|error| format!("{error:?}"))
    }

    pub fn lifecycle(
        &self,
        runtime: &mut EmbeddedRuntime,
        native: &dyn NativeBridge,
        target_id: &str,
        event: LifecycleEvent,
    ) -> Result<(), String> {
        runtime
            .lifecycle(target_id, event, native)
            .map_err(|error| format!("{error:?}"))
    }
}

pub fn monotonic_deadline(now: MonotonicMillis, ttl_ms: u64) -> MonotonicMillis {
    MonotonicMillis(now.0.saturating_add(ttl_ms))
}
