//! Phone-side facade. It owns presentation/connection metadata only; remote
//! lease/fence authority remains in `session::RemoteSessionStore` on the host.
use crate::host_endpoint::CapabilityView;
use crate::pairing::{Capability, Grants, PairRecord, PeerIdentity};
use crate::session::{Epoch, HandbackState, LeaseState, RemoteLease, SessionId, SessionState};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteSessionView {
    pub session_id: SessionId,
    pub generation: Epoch,
    pub fence: Epoch,
    pub lease_state: LeaseState,
    pub state: SessionState,
    pub expires_at: u64,
    pub remote_input: HandbackState,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MobileClient {
    pub phone: PeerIdentity,
    pub paired_computer: Option<PeerIdentity>,
    pub session: Option<RemoteSessionView>,
    pub capabilities: CapabilityView,
    pub retained_key: Option<String>,
}
impl MobileClient {
    pub fn new(phone: PeerIdentity) -> Self {
        Self {
            phone,
            paired_computer: None,
            session: None,
            capabilities: CapabilityView {
                target: String::new(),
                capabilities: Vec::new(),
            },
            retained_key: None,
        }
    }
    pub fn apply_pair(&mut self, pair: &PairRecord, now: u64) {
        if pair.phone == self.phone
            && now < pair.expires_at_ms
            && matches!(pair.state, crate::pairing::PairState::Active)
        {
            self.paired_computer = Some(pair.computer.clone());
        } else {
            self.paired_computer = None;
        }
    }
    pub fn apply_capabilities(&mut self, view: CapabilityView) {
        self.capabilities = view
    }
    pub fn open_remote(
        &mut self,
        session_id: SessionId,
        generation: Epoch,
        fence: Epoch,
        lease: RemoteLease,
    ) {
        if lease.state == LeaseState::Active && lease.expires_at > lease.issued_at {
            self.session = Some(RemoteSessionView {
                session_id,
                generation,
                fence,
                lease_state: LeaseState::Active,
                state: SessionState::Active,
                expires_at: lease.expires_at,
                remote_input: HandbackState::Remote,
            });
        } else {
            self.session = None;
        }
    }
    pub fn renew_remote(&mut self, lease: RemoteLease) {
        if let Some(s) = &mut self.session {
            // A disconnected, fenced, released, or expired lease is terminal for
            // this client view; renewal must not resurrect it from stale data.
            if s.state == SessionState::Active
                && s.lease_state == LeaseState::Active
                && lease.state == LeaseState::Active
                && lease.expires_at > s.expires_at
            {
                s.expires_at = lease.expires_at;
            }
        }
    }
    pub fn human_priority(&mut self) {
        if let Some(s) = &mut self.session {
            s.state = SessionState::Fenced;
            s.lease_state = LeaseState::Fenced;
            s.remote_input = HandbackState::HumanPriorityPending
        }
    }
    pub fn disconnected(&mut self) {
        if let Some(s) = &mut self.session {
            s.state = SessionState::Disconnected;
            s.lease_state = LeaseState::Fenced
        }
    }
    pub fn reconcile(&mut self, retained_key: Option<String>) -> Result<(), &'static str> {
        if retained_key.is_none() {
            return Err("retained key required");
        }
        self.retained_key = retained_key;
        Ok(())
    }
    pub fn allowed(&self, capability: Capability) -> bool {
        self.capabilities
            .capabilities
            .iter()
            .any(|c| c.class == capability && c.permitted)
    }
    pub fn granted_view(&self) -> Grants {
        Grants::only(
            self.capabilities
                .capabilities
                .iter()
                .filter(|c| c.supported && c.permitted)
                .map(|c| c.class),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reconnect_does_not_restore_remote_lease() {
        let mut c = MobileClient::new(PeerIdentity::new("p", "app").unwrap());
        c.open_remote(
            SessionId("s".into()),
            Epoch(1),
            Epoch(1),
            RemoteLease {
                id: crate::session::LeaseId(1),
                state: LeaseState::Active,
                issued_at: 0,
                expires_at: 10,
            },
        );
        c.disconnected();
        assert_eq!(c.session.as_ref().unwrap().lease_state, LeaseState::Fenced);
        assert_eq!(c.session.as_ref().unwrap().expires_at, 10);
    }
    #[test]
    fn renewal_cannot_resurrect_a_fenced_lease() {
        let mut c = MobileClient::new(PeerIdentity::new("p", "app").unwrap());
        c.open_remote(
            SessionId("s".into()),
            Epoch(1),
            Epoch(1),
            RemoteLease {
                id: crate::session::LeaseId(1),
                state: LeaseState::Active,
                issued_at: 0,
                expires_at: 10,
            },
        );
        c.disconnected();
        c.renew_remote(RemoteLease {
            id: crate::session::LeaseId(2),
            state: LeaseState::Active,
            issued_at: 11,
            expires_at: 100,
        });
        assert_eq!(c.session.as_ref().unwrap().lease_state, LeaseState::Fenced);
        assert_eq!(c.session.as_ref().unwrap().expires_at, 10);
    }
    #[test]
    fn retained_key_is_explicit_not_implicit_retry() {
        let mut c = MobileClient::new(PeerIdentity::new("p", "app").unwrap());
        assert_eq!(c.reconcile(None), Err("retained key required"));
        c.reconcile(Some("same-key".into())).unwrap();
        assert_eq!(c.retained_key.as_deref(), Some("same-key"));
    }
}
