//! Sole remote-session/lease/fence state machine. Reconnect never resurrects a
//! lease or queue, and durable idempotency remains exclusively in runtime hooks.
use std::collections::{BTreeMap, BTreeSet};

use mgo_core::phase1::target::RemoteLease as FrozenRemoteLease;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct PairId(pub String);
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct PeerId(pub String);
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct PrincipalId(pub String);
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct SessionId(pub String);
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct TargetId(pub String);
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Epoch(pub u64);
impl Epoch {
    pub fn next(self) -> Result<Self, SessionError> {
        self.0
            .checked_add(1)
            .map(Self)
            .ok_or(SessionError::Overflow)
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct LeaseId(pub u64);
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LeaseState {
    Active,
    Released,
    Fenced,
    Expired,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteLease {
    pub id: LeaseId,
    pub state: LeaseState,
    pub issued_at: u64,
    pub expires_at: u64,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionState {
    Acquiring,
    Active,
    Disconnected,
    Recovering,
    Fenced,
    Released,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteSession {
    pub id: SessionId,
    pub pair_id: PairId,
    pub peer_id: PeerId,
    pub principal: PrincipalId,
    pub target: TargetId,
    pub generation: Epoch,
    pub fence: Epoch,
    pub state: SessionState,
    pub lease: RemoteLease,
    pub transport_generation: u64,
}
impl RemoteSession {
    pub fn valid_at(&self, now: u64) -> bool {
        self.state == SessionState::Active
            && self.lease.state == LeaseState::Active
            && now >= self.lease.issued_at
            && now < self.lease.expires_at
    }
}

/// The runtime hook is a read/admission boundary, never a peer-owned ledger.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RetainedKeyOutcome {
    Completed,
    Failed,
    Unknown,
    NotFound,
}
pub trait AuthorityPort: Send + Sync {
    fn validate_authority(
        &self,
        pair_id: &PairId,
        principal: &PrincipalId,
        target: &TargetId,
        claim: u64,
        epoch: u64,
    ) -> Result<(), SessionError>;
    fn retained_key(
        &self,
        pair_id: &PairId,
        principal: &PrincipalId,
        key: &str,
    ) -> Result<RetainedKeyOutcome, SessionError>;
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CleanupFacts {
    pub held_inputs_released: bool,
    pub transient_sessions_closed: bool,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HandbackState {
    Remote,
    HumanPriorityPending,
    AwaitingCleanup,
    AwaitingReobservation,
    LocalHuman,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionError {
    InvalidRequest,
    UnknownPair,
    ExpiredPair,
    UnknownSession,
    StaleGeneration,
    StaleFence,
    LeaseNotActive,
    LeaseExpired,
    QueuedWorkDiscarded,
    AuthorityDenied,
    LedgerUnavailable,
    Overflow,
}
impl SessionError {
    pub fn closed(&self) -> bool {
        !matches!(self, Self::InvalidRequest | Self::UnknownSession)
    }
}

#[derive(Debug, Clone)]
pub struct SessionAcquisition {
    pub pair_id: PairId,
    pub peer_id: PeerId,
    pub principal: PrincipalId,
    pub target: TargetId,
    pub generation: Epoch,
    pub fence: Epoch,
    pub now: u64,
    pub ttl_ms: u64,
}

/// One store per deployment runtime. Host and mobile deployments may each own an
/// instance; no other module is allowed to model remote leases, fences, or queues.
#[derive(Default)]
pub struct RemoteSessionStore {
    sessions: BTreeMap<SessionId, RemoteSession>,
    queued: BTreeMap<SessionId, BTreeSet<String>>,
    next_id: u64,
    next_lease: u64,
    handback: BTreeMap<SessionId, HandbackState>,
    frozen_remote_leases: BTreeMap<SessionId, FrozenRemoteLease>,
}
impl RemoteSessionStore {
    pub fn acquire(&mut self, request: SessionAcquisition) -> Result<RemoteSession, SessionError> {
        self.acquire_with_fence(SessionAcquisition {
            fence: Epoch(1),
            ..request
        })
    }

    pub fn acquire_with_fence(
        &mut self,
        request: SessionAcquisition,
    ) -> Result<RemoteSession, SessionError> {
        let SessionAcquisition {
            pair_id,
            peer_id,
            principal,
            target,
            generation,
            fence,
            now,
            ttl_ms,
        } = request;
        if generation == Epoch(0) || fence == Epoch(0) || ttl_ms == 0 {
            return Err(SessionError::InvalidRequest);
        }
        self.next_id = self.next_id.checked_add(1).ok_or(SessionError::Overflow)?;
        self.next_lease = self
            .next_lease
            .checked_add(1)
            .ok_or(SessionError::Overflow)?;
        let expires_at = now.checked_add(ttl_ms).ok_or(SessionError::Overflow)?;
        let id = SessionId(format!("remote-session-{}", self.next_id));
        let s = RemoteSession {
            id: id.clone(),
            pair_id,
            peer_id,
            principal,
            target,
            generation,
            fence,
            state: SessionState::Active,
            lease: RemoteLease {
                id: LeaseId(self.next_lease),
                state: LeaseState::Active,
                issued_at: now,
                expires_at,
            },
            transport_generation: 0,
        };
        self.sessions.insert(id.clone(), s.clone());
        self.queued.insert(id.clone(), BTreeSet::new());
        self.handback.insert(id.clone(), HandbackState::Remote);
        Ok(s)
    }
    pub fn get(&self, id: &SessionId) -> Option<&RemoteSession> {
        self.sessions.get(id)
    }
    pub fn frozen_remote_lease(&self, id: &SessionId) -> Option<&FrozenRemoteLease> {
        self.frozen_remote_leases.get(id)
    }
    pub fn issue_frozen_remote_lease(
        &mut self,
        lease: FrozenRemoteLease,
        observed_at: u64,
    ) -> Result<(), SessionError> {
        let id = SessionId(lease.target_session_id.as_str().to_owned());
        let session = self.sessions.get(&id).ok_or(SessionError::UnknownSession)?;
        if !session.valid_at(observed_at)
            || session.generation.0 != lease.target_session_generation.get()
            || session.fence.0 != lease.fence_epoch.get()
            || self.frozen_remote_leases.contains_key(&id)
        {
            return Err(SessionError::StaleFence);
        }
        let session = self
            .sessions
            .get_mut(&id)
            .ok_or(SessionError::UnknownSession)?;
        session.lease.expires_at = session.lease.expires_at.max(lease.expires_at.0);
        self.frozen_remote_leases.insert(id, lease);
        Ok(())
    }
    pub fn renew_frozen_remote_lease(
        &mut self,
        previous: &FrozenRemoteLease,
        renewed: FrozenRemoteLease,
        observed_at: u64,
    ) -> Result<(), SessionError> {
        let id = SessionId(previous.target_session_id.as_str().to_owned());
        let current = self
            .frozen_remote_leases
            .get(&id)
            .ok_or(SessionError::LeaseNotActive)?;
        if current != previous
            || renewed.lease_id != previous.lease_id
            || renewed.issued_at != previous.issued_at
            || renewed.expires_at <= previous.expires_at
            || observed_at < previous.issued_at.0
            || observed_at >= previous.expires_at.0
        {
            return Err(SessionError::InvalidRequest);
        }
        let session = self
            .sessions
            .get_mut(&id)
            .ok_or(SessionError::UnknownSession)?;
        if !session.valid_at(observed_at)
            || session.generation.0 != previous.target_session_generation.get()
            || session.fence.0 != previous.fence_epoch.get()
            || renewed.expires_at.0 <= observed_at
        {
            return Err(SessionError::StaleFence);
        }
        // Keep the simplified lease and the frozen WP1 lease on one clock,
        // without allowing a shorter remote lease to shorten the enclosing
        // session. Otherwise later host authorization would disagree with the
        // full PeerSessionHandle and remote-lease authority would diverge.
        session.lease.expires_at = session.lease.expires_at.max(renewed.expires_at.0);
        self.frozen_remote_leases.insert(id, renewed);
        Ok(())
    }
    pub fn fence_frozen_remote_lease(
        &mut self,
        lease: &FrozenRemoteLease,
        next_fence: Epoch,
        observed_at: u64,
    ) -> Result<(), SessionError> {
        let id = SessionId(lease.target_session_id.as_str().to_owned());
        if self.frozen_remote_leases.get(&id) != Some(lease) {
            return Err(SessionError::StaleFence);
        }
        let session = self
            .sessions
            .get_mut(&id)
            .ok_or(SessionError::UnknownSession)?;
        if session.generation.0 != lease.target_session_generation.get()
            || session.fence.0 != lease.fence_epoch.get()
            || next_fence.0 <= session.fence.0
        {
            return Err(SessionError::StaleFence);
        }
        session.fence = next_fence;
        session.state = SessionState::Fenced;
        session.lease.state = LeaseState::Fenced;
        self.queued.insert(id.clone(), BTreeSet::new());
        self.frozen_remote_leases.remove(&id);
        let _ = observed_at;
        Ok(())
    }
    pub fn revoke_frozen_remote_lease(
        &mut self,
        lease: &FrozenRemoteLease,
        observed_at: u64,
    ) -> Result<(), SessionError> {
        let id = SessionId(lease.target_session_id.as_str().to_owned());
        if self.frozen_remote_leases.get(&id) != Some(lease) {
            return Err(SessionError::StaleFence);
        }
        let session = self
            .sessions
            .get_mut(&id)
            .ok_or(SessionError::UnknownSession)?;
        if session.generation.0 != lease.target_session_generation.get()
            || session.fence.0 != lease.fence_epoch.get()
        {
            return Err(SessionError::StaleFence);
        }
        session.state = SessionState::Fenced;
        session.lease.state = LeaseState::Fenced;
        session.fence = session.fence.next()?;
        self.queued.insert(id.clone(), BTreeSet::new());
        self.frozen_remote_leases.remove(&id);
        let _ = observed_at;
        Ok(())
    }
    pub fn handback(&self, id: &SessionId) -> Option<HandbackState> {
        self.handback.get(id).copied()
    }
    fn mutable_active(
        &mut self,
        id: &SessionId,
        generation: Epoch,
        fence: Epoch,
        now: u64,
    ) -> Result<&mut RemoteSession, SessionError> {
        let s = self
            .sessions
            .get_mut(id)
            .ok_or(SessionError::UnknownSession)?;
        if s.generation != generation {
            return Err(SessionError::StaleGeneration);
        }
        if s.fence != fence {
            return Err(SessionError::StaleFence);
        }
        if !s.valid_at(now) {
            if s.state == SessionState::Active && now >= s.lease.expires_at {
                s.lease.state = LeaseState::Expired;
            }
            return Err(SessionError::LeaseNotActive);
        }
        Ok(s)
    }
    pub fn renew(
        &mut self,
        id: &SessionId,
        generation: Epoch,
        fence: Epoch,
        now: u64,
        ttl_ms: u64,
    ) -> Result<RemoteSession, SessionError> {
        if ttl_ms == 0 {
            return Err(SessionError::InvalidRequest);
        }
        let s = self.mutable_active(id, generation, fence, now)?;
        let renewed_expiry = now.checked_add(ttl_ms).ok_or(SessionError::Overflow)?;
        if renewed_expiry <= s.lease.expires_at {
            return Err(SessionError::InvalidRequest);
        }
        s.lease.expires_at = renewed_expiry;
        Ok(s.clone())
    }
    pub fn release(
        &mut self,
        id: &SessionId,
        generation: Epoch,
        fence: Epoch,
        now: u64,
    ) -> Result<(), SessionError> {
        let s = self.mutable_active(id, generation, fence, now)?;
        s.lease.state = LeaseState::Released;
        s.state = SessionState::Released;
        self.frozen_remote_leases.remove(id);
        self.queued.insert(id.clone(), BTreeSet::new());
        Ok(())
    }
    pub fn fence(
        &mut self,
        id: &SessionId,
        generation: Epoch,
        _now: u64,
    ) -> Result<(), SessionError> {
        let s = self
            .sessions
            .get_mut(id)
            .ok_or(SessionError::UnknownSession)?;
        if s.generation != generation {
            return Err(SessionError::StaleGeneration);
        }
        s.fence = s.fence.next()?;
        s.state = SessionState::Fenced;
        s.lease.state = LeaseState::Fenced;
        self.frozen_remote_leases.remove(id);
        self.queued.insert(id.clone(), BTreeSet::new());
        Ok(())
    }
    pub fn fence_pair(&mut self, pair_id: &PairId, now: u64) -> Result<usize, SessionError> {
        let mut ids = Vec::new();
        let mut n = 0;
        for s in self.sessions.values() {
            if &s.pair_id == pair_id
                && !matches!(s.state, SessionState::Released | SessionState::Fenced)
            {
                ids.push((s.id.clone(), s.generation, s.fence.next()?));
                n += 1;
            }
        }
        // Validate all epochs before mutating any session, so overflow cannot
        // leave a pair partially fenced or turn revocation into a panic path.
        for (id, _generation, next_fence) in ids {
            let s = self
                .sessions
                .get_mut(&id)
                .ok_or(SessionError::UnknownSession)?;
            s.fence = next_fence;
            s.state = SessionState::Fenced;
            s.lease.state = LeaseState::Fenced;
            self.frozen_remote_leases.remove(&id);
            self.queued.insert(id, BTreeSet::new());
        }
        let _ = now;
        Ok(n)
    }
    pub fn disconnect(&mut self, id: &SessionId, generation: Epoch) -> Result<(), SessionError> {
        let s = self
            .sessions
            .get_mut(id)
            .ok_or(SessionError::UnknownSession)?;
        if s.generation != generation {
            return Err(SessionError::StaleGeneration);
        }
        s.state = SessionState::Disconnected;
        s.lease.state = LeaseState::Fenced;
        self.frozen_remote_leases.remove(id);
        self.queued.insert(id.clone(), BTreeSet::new());
        Ok(())
    }
    pub fn queue(
        &mut self,
        id: &SessionId,
        generation: Epoch,
        fence: Epoch,
        operation: &str,
        now: u64,
    ) -> Result<(), SessionError> {
        self.mutable_active(id, generation, fence, now)?;
        if self.handback.get(id) != Some(&HandbackState::Remote) {
            return Err(SessionError::AuthorityDenied);
        }
        let q = self.queued.get_mut(id).unwrap();
        if !q.insert(operation.to_string()) {
            return Err(SessionError::InvalidRequest);
        }
        Ok(())
    }
    pub fn authorize(
        &mut self,
        id: &SessionId,
        generation: Epoch,
        fence: Epoch,
        operation: &str,
        now: u64,
    ) -> Result<(), SessionError> {
        self.mutable_active(id, generation, fence, now)?;
        if self.handback.get(id) != Some(&HandbackState::Remote) {
            return Err(SessionError::AuthorityDenied);
        }
        let _ = operation;
        Ok(())
    }
    pub fn queued_count(&self, id: &SessionId) -> usize {
        self.queued.get(id).map_or(0, BTreeSet::len)
    }
    pub fn dispatch(
        &mut self,
        id: &SessionId,
        generation: Epoch,
        fence: Epoch,
        operation: &str,
        now: u64,
    ) -> Result<(), SessionError> {
        self.mutable_active(id, generation, fence, now)?;
        if self.handback.get(id) != Some(&HandbackState::Remote) {
            return Err(SessionError::AuthorityDenied);
        }
        if !self.queued.get_mut(id).unwrap().remove(operation) {
            return Err(SessionError::QueuedWorkDiscarded);
        }
        Ok(())
    }
    pub fn human_priority(
        &mut self,
        id: &SessionId,
        generation: Epoch,
        now: u64,
    ) -> Result<(), SessionError> {
        self.fence(id, generation, now)?;
        self.handback
            .insert(id.clone(), HandbackState::HumanPriorityPending);
        Ok(())
    }
    pub fn report_cleanup(
        &mut self,
        id: &SessionId,
        generation: Epoch,
        facts: CleanupFacts,
    ) -> Result<(), SessionError> {
        let s = self.sessions.get(id).ok_or(SessionError::UnknownSession)?;
        if s.generation != generation {
            return Err(SessionError::StaleGeneration);
        }
        if !facts.held_inputs_released || !facts.transient_sessions_closed {
            return Err(SessionError::AuthorityDenied);
        }
        if self.handback.get(id) != Some(&HandbackState::HumanPriorityPending) {
            return Err(SessionError::AuthorityDenied);
        }
        self.handback
            .insert(id.clone(), HandbackState::AwaitingReobservation);
        Ok(())
    }
    pub fn report_reobservation(
        &mut self,
        id: &SessionId,
        generation: Epoch,
    ) -> Result<(), SessionError> {
        let s = self.sessions.get(id).ok_or(SessionError::UnknownSession)?;
        if s.generation != generation {
            return Err(SessionError::StaleGeneration);
        }
        if self.handback.get(id) != Some(&HandbackState::AwaitingReobservation) {
            return Err(SessionError::AuthorityDenied);
        }
        self.handback.insert(id.clone(), HandbackState::LocalHuman);
        Ok(())
    }
}

pub mod port;
pub use port::*;

#[cfg(test)]
mod tests {
    use super::*;
    fn acquire(s: &mut RemoteSessionStore) -> RemoteSession {
        s.acquire(SessionAcquisition {
            pair_id: PairId("p".into()),
            peer_id: PeerId("phone".into()),
            principal: PrincipalId("actor".into()),
            target: TargetId("desktop".into()),
            generation: Epoch(1),
            fence: Epoch(1),
            now: 10,
            ttl_ms: 100,
        })
        .unwrap()
    }
    #[test]
    fn revocation_fences_before_any_later_dispatch() {
        let mut s = RemoteSessionStore::default();
        let r = acquire(&mut s);
        s.queue(&r.id, r.generation, r.fence, "op", 11).unwrap();
        assert_eq!(s.fence_pair(&r.pair_id, 12), Ok(1));
        assert_eq!(
            s.dispatch(&r.id, r.generation, r.fence, "op", 13),
            Err(SessionError::StaleFence)
        );
        assert_eq!(s.queued_count(&r.id), 0);
    }
    #[test]
    fn reconnect_never_restores_lease_or_queue() {
        let mut s = RemoteSessionStore::default();
        let old = acquire(&mut s);
        s.queue(&old.id, old.generation, old.fence, "op", 11)
            .unwrap();
        s.disconnect(&old.id, old.generation).unwrap();
        assert_eq!(
            s.renew(&old.id, old.generation, old.fence, 12, 100),
            Err(SessionError::LeaseNotActive)
        );
        let new = s
            .acquire(SessionAcquisition {
                pair_id: old.pair_id.clone(),
                peer_id: old.peer_id.clone(),
                principal: old.principal.clone(),
                target: old.target.clone(),
                generation: Epoch(2),
                fence: Epoch(1),
                now: 12,
                ttl_ms: 100,
            })
            .unwrap();
        assert_ne!(old.id, new.id);
        assert_eq!(s.queued_count(&new.id), 0);
        assert_eq!(s.queued_count(&old.id), 0);
    }
    #[test]
    fn disconnect_discards_queued_actions_and_dispatch_cannot_replay() {
        let mut s = RemoteSessionStore::default();
        let r = acquire(&mut s);
        s.queue(&r.id, r.generation, r.fence, "op", 11).unwrap();
        s.disconnect(&r.id, r.generation).unwrap();
        assert_eq!(s.queued_count(&r.id), 0);
        assert_eq!(
            s.dispatch(&r.id, r.generation, r.fence, "op", 12),
            Err(SessionError::LeaseNotActive)
        );
    }
    #[test]
    fn release_and_expiry_are_terminal() {
        let mut s = RemoteSessionStore::default();
        let r = acquire(&mut s);
        assert_eq!(
            s.renew(&r.id, r.generation, r.fence, 110, 10),
            Err(SessionError::LeaseNotActive)
        );
        let r2 = s
            .acquire(SessionAcquisition {
                pair_id: PairId("q".into()),
                peer_id: PeerId("p".into()),
                principal: PrincipalId("a".into()),
                target: TargetId("t".into()),
                generation: Epoch(1),
                fence: Epoch(1),
                now: 10,
                ttl_ms: 5,
            })
            .unwrap();
        assert_eq!(s.queued_count(&r2.id), 0);
    }
    #[test]
    fn human_handback_requires_cleanup_and_reobservation() {
        let mut s = RemoteSessionStore::default();
        let r = acquire(&mut s);
        s.human_priority(&r.id, r.generation, 11).unwrap();
        assert_eq!(
            s.report_cleanup(
                &r.id,
                r.generation,
                CleanupFacts {
                    held_inputs_released: true,
                    transient_sessions_closed: false
                }
            ),
            Err(SessionError::AuthorityDenied)
        );
        s.report_cleanup(
            &r.id,
            r.generation,
            CleanupFacts {
                held_inputs_released: true,
                transient_sessions_closed: true,
            },
        )
        .unwrap();
        assert_eq!(s.report_reobservation(&r.id, r.generation), Ok(()));
        assert_eq!(s.handback(&r.id), Some(HandbackState::LocalHuman));
    }
    #[test]
    fn renewal_must_strictly_advance_expiry() {
        let mut s = RemoteSessionStore::default();
        let r = acquire(&mut s);
        assert_eq!(
            s.renew(&r.id, r.generation, r.fence, 10, 100),
            Err(SessionError::InvalidRequest)
        );
        let renewed = s.renew(&r.id, r.generation, r.fence, 11, 100).unwrap();
        assert_eq!(renewed.lease.expires_at, 111);
    }
    #[test]
    fn lease_and_fence_generations_are_distinct() {
        let mut s = RemoteSessionStore::default();
        let r = acquire(&mut s);
        s.fence(&r.id, r.generation, 11).unwrap();
        let f = s.get(&r.id).unwrap().fence;
        assert_eq!(
            s.dispatch(&r.id, r.generation, f, "op", 12),
            Err(SessionError::LeaseNotActive)
        );
        assert_eq!(
            s.queue(&r.id, Epoch(2), f, "op", 12),
            Err(SessionError::StaleGeneration)
        );
    }
}
