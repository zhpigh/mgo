//! Runtime-supplied authentication and endpoint-permission hooks.
//!
//! These traits contain no pairing, transport, remote-session, or lease state
//! machine. WP4b's `PeerBridgePort` remains the sole peer implementation.

use std::sync::Arc;

use mgo_core::{
    peer_ports::{PeerBridgeError, PeerBridgeOperation, RemotePrincipalRequest},
    phase1::{
        error::ErrorCode,
        human::ActorIdentity,
        identity::{PairingId, PeerId, TimestampMs},
    },
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerAuthenticationEvidence {
    pub pairing_id: PairingId,
    pub peer_id: PeerId,
    pub authenticated_at: TimestampMs,
    pub expires_at: TimestampMs,
}

/// OS/backend credential verification hook. It returns evidence only; it does
/// not own pairing state or decide remote session lifecycle.
pub trait PeerCredentialAuthenticator: Send + Sync {
    fn authenticate(
        &self,
        pairing_id: &PairingId,
        peer_id: &PeerId,
        proof: &[u8],
        presented_at: TimestampMs,
    ) -> Result<PeerAuthenticationEvidence, ErrorCode>;
}

/// Endpoint permission hook consumed by the shared port after actor
/// authentication (currently open/renew/map/authorize). Pair/authenticate use
/// `PeerCredentialAuthenticator`; secrets and raw action content are never accepted.
pub trait EndpointPermissionHook: Send + Sync {
    fn authorize(
        &self,
        actor: &ActorIdentity,
        operation: PeerBridgeOperation,
        pairing_id: &PairingId,
        peer_id: &PeerId,
    ) -> Result<(), ErrorCode>;
}

/// Typed runtime attestation for a remote principal. The caller's asserted
/// actor ID is intentionally absent from this trust boundary.
pub trait RemotePrincipalAuthenticator: Send + Sync {
    fn attest(&self, request: &RemotePrincipalRequest) -> Result<ActorIdentity, PeerBridgeError>;
}

pub struct EndpointPolicyAdapter<E: EndpointPermissionHook> {
    hook: Arc<E>,
    pairing_id: PairingId,
    peer_id: PeerId,
}

impl<E: EndpointPermissionHook> EndpointPolicyAdapter<E> {
    pub fn new(hook: Arc<E>, pairing_id: PairingId, peer_id: PeerId) -> Self {
        Self {
            hook,
            pairing_id,
            peer_id,
        }
    }
}

impl<E: EndpointPermissionHook> mgo_core::peer_ports::PeerPolicyHook for EndpointPolicyAdapter<E> {
    fn authorize(
        &self,
        actor: &ActorIdentity,
        operation: PeerBridgeOperation,
    ) -> Result<(), PeerBridgeError> {
        self.hook
            .authorize(actor, operation, &self.pairing_id, &self.peer_id)
            .map_err(|error| match error {
                ErrorCode::PermissionDenied => PeerBridgeError::PermissionDenied,
                ErrorCode::OwnershipUncertain | ErrorCode::LedgerUnavailable => {
                    PeerBridgeError::AuthorityUnavailable
                }
                _ => PeerBridgeError::PolicyDenied,
            })
    }
}
