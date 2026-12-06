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

/// OS-obtained evidence about the peer at the other end of a local IPC
/// connection.
///
/// Only an OS/broker adapter constructs this value; nothing an IPC caller sends
/// is accepted as evidence. The authenticator derives the actor class from these
/// facts, so a caller can never assert that it is the human.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppPeerEvidence {
    peer_uid: u32,
    host_uid: u32,
    installation_id: String,
}

impl AppPeerEvidence {
    /// Record what the OS reported. `peer_uid` must come from the kernel's
    /// socket credential, not from a request field.
    pub fn from_os_peer(peer_uid: u32, host_uid: u32, installation_id: impl Into<String>) -> Self {
        Self {
            peer_uid,
            host_uid,
            installation_id: installation_id.into(),
        }
    }

    pub fn peer_uid(&self) -> u32 {
        self.peer_uid
    }

    pub fn host_uid(&self) -> u32 {
        self.host_uid
    }

    pub fn installation_id(&self) -> &str {
        &self.installation_id
    }

    /// True only when the peer runs in the host app's own sandbox.
    pub fn same_sandbox(&self) -> bool {
        self.peer_uid == self.host_uid
    }
}

/// OS-attested evidence that a human is present and authenticated.
///
/// `from_os_user_authentication` is for the platform broker, which calls it only
/// after the OS confirmed a biometric or device-credential authentication for
/// the foreground app. The authenticator refuses the human class otherwise.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HumanPresence {
    verified: bool,
    foreground: bool,
    screen_locked: bool,
}

impl HumanPresence {
    /// No OS attestation is available; the human class must be refused.
    pub const fn absent() -> Self {
        Self {
            verified: false,
            foreground: false,
            screen_locked: false,
        }
    }

    /// Record a completed OS user-authentication result.
    pub const fn from_os_user_authentication(foreground: bool, screen_locked: bool) -> Self {
        Self {
            verified: true,
            foreground,
            screen_locked,
        }
    }

    pub const fn verified(&self) -> bool {
        self.verified
    }

    fn permits_human(&self) -> bool {
        self.verified && self.foreground && !self.screen_locked
    }
}

/// The platform broker the authenticator reads evidence from.
///
/// An implementation is the trusted OS boundary (Binder uid + PackageManager on
/// Android, `SO_PEERCRED` on Unix). It returns facts; the authenticator decides
/// the class. No method accepts an [`ActorClass`].
pub trait OsEvidenceBroker: Send + Sync {
    fn app_peer(&self, app_id: &str, installation_id: &str) -> Result<AppPeerEvidence, String>;
    fn human_presence(&self) -> HumanPresence;
}

/// A real [`LocalIpcAuthenticator`] whose actor class is derived from broker
/// evidence and never supplied by the caller.
#[derive(Debug, Clone, Copy, Default)]
pub struct BrokeredLocalIpcAuthenticator<B: OsEvidenceBroker> {
    broker: B,
}

impl<B: OsEvidenceBroker> BrokeredLocalIpcAuthenticator<B> {
    pub fn new(broker: B) -> Self {
        Self { broker }
    }

    pub fn broker(&self) -> &B {
        &self.broker
    }
}

impl<B: OsEvidenceBroker> LocalIpcAuthenticator for BrokeredLocalIpcAuthenticator<B> {
    fn authenticate_app_caller(
        &self,
        app_id: &str,
        installation_id: &str,
        actor_id: &str,
    ) -> Result<LocalActor, String> {
        if app_id.is_empty() || installation_id.is_empty() || actor_id.is_empty() {
            return Err("unauthenticated_local_ipc".into());
        }
        let evidence = self.broker.app_peer(app_id, installation_id)?;
        if !evidence.same_sandbox() || evidence.installation_id() != installation_id {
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
        if !self.broker.human_presence().permits_human() {
            return Err("unauthenticated_local_human".into());
        }
        Ok(LocalActor::new(
            format!("human:{actor_id}"),
            ActorClass::LocalHuman,
        ))
    }
}

/// A broker backed by the kernel's peer credentials for an already-accepted
/// local socket.
///
/// The peer uid is read from the socket, so an IPC client cannot claim to be the
/// host app. Human presence is not derivable from a socket credential; the host
/// app must supply the OS authentication result it obtained from the platform's
/// biometric/device-credential prompt, or [`HumanPresence::absent`].
#[cfg(unix)]
#[derive(Debug, Clone)]
pub struct PeerCredentialBroker {
    evidence: AppPeerEvidence,
    human_presence: HumanPresence,
}

#[cfg(unix)]
impl PeerCredentialBroker {
    /// Build the broker from an accepted socket. Both the peer uid and the host
    /// uid are read from the OS; neither is a caller argument.
    pub fn from_accepted_connection(
        stream: &std::os::unix::net::UnixStream,
        installation_id: impl Into<String>,
        human_presence: HumanPresence,
    ) -> Result<Self, String> {
        let host_uid = crate::peer_cred::current_uid()
            .map_err(|_| "peer_credential_unavailable".to_string())?;
        let peer_uid = crate::peer_cred::peer_uid(stream)
            .map_err(|_| "peer_credential_unavailable".to_string())?;
        Ok(Self {
            evidence: AppPeerEvidence::from_os_peer(peer_uid, host_uid, installation_id),
            human_presence,
        })
    }

    pub fn evidence(&self) -> &AppPeerEvidence {
        &self.evidence
    }
}

#[cfg(unix)]
impl OsEvidenceBroker for PeerCredentialBroker {
    fn app_peer(&self, _app_id: &str, _installation_id: &str) -> Result<AppPeerEvidence, String> {
        Ok(self.evidence.clone())
    }

    fn human_presence(&self) -> HumanPresence {
        self.human_presence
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
