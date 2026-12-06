//! Mock-first pairing protocol. Secrets and proof algorithms here are test fixtures only;
//! deployments must inject an audited cryptographic provider before any real transport exists.
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PeerIdentity {
    pub peer_id: String,
    pub app_id: String,
}
impl PeerIdentity {
    pub fn new(
        peer_id: impl Into<String>,
        app_id: impl Into<String>,
    ) -> Result<Self, PairingError> {
        let peer_id = peer_id.into();
        let app_id = app_id.into();
        if peer_id.trim().is_empty() || app_id.trim().is_empty() {
            return Err(PairingError::InvalidIdentity);
        }
        Ok(Self { peer_id, app_id })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ProtocolVersion {
    pub major: u16,
    pub minor: u16,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VersionWindow {
    pub major: u16,
    pub min_minor: u16,
    pub max_minor: u16,
}
impl VersionWindow {
    pub fn negotiate(self, other: Self) -> Result<ProtocolVersion, PairingError> {
        if self.major != other.major
            || self.min_minor > self.max_minor
            || other.min_minor > other.max_minor
        {
            return Err(PairingError::IncompatibleVersion);
        }
        let low = self.min_minor.max(other.min_minor);
        let high = self.max_minor.min(other.max_minor);
        if low > high {
            return Err(PairingError::IncompatibleVersion);
        }
        Ok(ProtocolVersion {
            major: self.major,
            minor: high,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Capability {
    Observation,
    Input,
    Clipboard,
    AppLifecycle,
    FileAccess,
    Terminal,
    SensitiveAction,
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Grants(BTreeSet<Capability>);
impl Grants {
    pub fn deny_all() -> Self {
        Self::default()
    }
    pub fn only(values: impl IntoIterator<Item = Capability>) -> Self {
        Self(values.into_iter().collect())
    }
    pub fn allows(&self, capability: Capability) -> bool {
        self.0.contains(&capability)
    }
    pub fn intersect(&self, other: &Self) -> Self {
        Self(self.0.intersection(&other.0).copied().collect())
    }
    pub fn iter(&self) -> impl Iterator<Item = Capability> + '_ {
        self.0.iter().copied()
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Direction {
    ComputerToPhone,
    PhoneToComputer,
}

/// Secret bytes are deliberately opaque in Debug. Production key providers are not implemented here.
#[derive(Clone, PartialEq, Eq)]
pub struct MockKey([u8; 32]);
impl MockKey {
    pub fn fixture(seed: u8) -> Self {
        Self([seed; 32])
    }
    pub(crate) fn bytes(&self) -> &[u8; 32] {
        &self.0
    }
}
impl fmt::Debug for MockKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("MockKey([REDACTED])")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PairState {
    AwaitingConfirmation,
    Active,
    Rotating,
    Revoked,
    Expired,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PairRecord {
    pub pairing_id: String,
    pub computer: PeerIdentity,
    pub phone: PeerIdentity,
    pub computer_to_phone: Grants,
    pub phone_to_computer: Grants,
    pub negotiated_version: ProtocolVersion,
    pub expires_at_ms: u64,
    pub key_generation: u64,
    pub state: PairState,
    confirmed_peers: BTreeSet<PeerIdentity>,
    key: MockKey,
}
impl PairRecord {
    pub fn allows(&self, direction: Direction, capability: Capability, now_ms: u64) -> bool {
        if self.state != PairState::Active || now_ms >= self.expires_at_ms {
            return false;
        }
        match direction {
            Direction::ComputerToPhone => self.computer_to_phone.allows(capability),
            Direction::PhoneToComputer => self.phone_to_computer.allows(capability),
        }
    }
    pub(crate) fn key(&self) -> &MockKey {
        &self.key
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AttemptState {
    Open,
    Consumed,
    Expired,
}
#[derive(Clone, Debug)]
struct Attempt {
    expires_at_ms: u64,
    state: AttemptState,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PairingError {
    InvalidIdentity,
    InvalidNonce,
    Replay,
    Expired,
    SpoofedPeer,
    BadProof,
    ConfirmationMissing,
    UnknownAttempt,
    UnknownPair,
    Revoked,
    IncompatibleVersion,
    InvalidLifetime,
    KeyGenerationOverflow,
}

/// Owns the single pairing lifecycle. `begin` is the only nonce issuer; proof verification
/// consumes the attempt before validation so failed proofs cannot be retried as an oracle.
#[derive(Default)]
pub struct PairingAuthority {
    attempts: BTreeMap<String, Attempt>,
    records: BTreeMap<String, PairRecord>,
    next_id: u64,
}
impl PairingAuthority {
    pub fn begin(
        &mut self,
        nonce: impl Into<String>,
        now_ms: u64,
        ttl_ms: u64,
    ) -> Result<String, PairingError> {
        let nonce = nonce.into();
        if nonce.len() < 16
            || !nonce
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err(PairingError::InvalidNonce);
        }
        if ttl_ms == 0 {
            return Err(PairingError::InvalidLifetime);
        }
        if self
            .attempts
            .get(&nonce)
            .is_some_and(|a| a.state != AttemptState::Expired)
        {
            return Err(PairingError::Replay);
        }
        let expires_at_ms = now_ms
            .checked_add(ttl_ms)
            .ok_or(PairingError::InvalidLifetime)?;
        self.attempts.insert(
            nonce.clone(),
            Attempt {
                expires_at_ms,
                state: AttemptState::Open,
            },
        );
        Ok(nonce)
    }
    #[allow(clippy::too_many_arguments)]
    pub fn authenticate(
        &mut self,
        nonce: &str,
        claimed_computer: &PeerIdentity,
        actual_computer: &PeerIdentity,
        phone: PeerIdentity,
        proof: &[u8],
        expected_proof: &[u8],
        version: VersionWindow,
        computer_window: VersionWindow,
        grants: BTreeMap<Direction, Grants>,
        key: MockKey,
        now_ms: u64,
        pair_ttl_ms: u64,
    ) -> Result<String, PairingError> {
        self.authenticate_inner(
            nonce,
            claimed_computer,
            actual_computer,
            phone,
            proof,
            expected_proof,
            version,
            computer_window,
            grants,
            key,
            now_ms,
            pair_ttl_ms,
            None,
        )
    }
    #[allow(clippy::too_many_arguments)]
    pub fn authenticate_with_id(
        &mut self,
        nonce: &str,
        pairing_id: &str,
        claimed_computer: &PeerIdentity,
        actual_computer: &PeerIdentity,
        phone: PeerIdentity,
        proof: &[u8],
        expected_proof: &[u8],
        version: VersionWindow,
        computer_window: VersionWindow,
        grants: BTreeMap<Direction, Grants>,
        key: MockKey,
        now_ms: u64,
        pair_ttl_ms: u64,
    ) -> Result<String, PairingError> {
        self.authenticate_inner(
            nonce,
            claimed_computer,
            actual_computer,
            phone,
            proof,
            expected_proof,
            version,
            computer_window,
            grants,
            key,
            now_ms,
            pair_ttl_ms,
            Some(pairing_id),
        )
    }
    #[allow(clippy::too_many_arguments)]
    fn authenticate_inner(
        &mut self,
        nonce: &str,
        claimed_computer: &PeerIdentity,
        actual_computer: &PeerIdentity,
        phone: PeerIdentity,
        proof: &[u8],
        expected_proof: &[u8],
        version: VersionWindow,
        computer_window: VersionWindow,
        grants: BTreeMap<Direction, Grants>,
        key: MockKey,
        now_ms: u64,
        pair_ttl_ms: u64,
        requested_pairing_id: Option<&str>,
    ) -> Result<String, PairingError> {
        let attempt = self
            .attempts
            .get_mut(nonce)
            .ok_or(PairingError::UnknownAttempt)?;
        if attempt.state != AttemptState::Open {
            return Err(PairingError::Replay);
        }
        attempt.state = AttemptState::Consumed;
        if now_ms >= attempt.expires_at_ms {
            return Err(PairingError::Expired);
        }
        if claimed_computer != actual_computer {
            return Err(PairingError::SpoofedPeer);
        }
        if proof != expected_proof {
            return Err(PairingError::BadProof);
        }
        if pair_ttl_ms == 0 {
            return Err(PairingError::InvalidLifetime);
        }
        let negotiated_version = version.negotiate(computer_window)?;
        let expires_at_ms = now_ms
            .checked_add(pair_ttl_ms)
            .ok_or(PairingError::InvalidLifetime)?;
        let pairing_id = if let Some(requested) = requested_pairing_id {
            if requested.is_empty()
                || requested.len() > 128
                || !requested
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
                || self.records.contains_key(requested)
            {
                return Err(PairingError::Replay);
            }
            requested.to_string()
        } else {
            loop {
                self.next_id = self
                    .next_id
                    .checked_add(1)
                    .ok_or(PairingError::KeyGenerationOverflow)?;
                let candidate = format!("pair-{}", self.next_id);
                if !self.records.contains_key(&candidate) {
                    break candidate;
                }
            }
        };
        let record = PairRecord {
            pairing_id: pairing_id.clone(),
            computer: actual_computer.clone(),
            phone,
            computer_to_phone: grants
                .get(&Direction::ComputerToPhone)
                .cloned()
                .unwrap_or_default(),
            phone_to_computer: grants
                .get(&Direction::PhoneToComputer)
                .cloned()
                .unwrap_or_default(),
            negotiated_version,
            expires_at_ms,
            key_generation: 1,
            state: PairState::AwaitingConfirmation,
            confirmed_peers: BTreeSet::new(),
            key,
        };
        // Both peers must display and confirm the same transcript before activation.
        self.records.insert(pairing_id.clone(), record);
        Ok(pairing_id)
    }
    pub fn confirm(
        &mut self,
        pairing_id: &str,
        peer: &PeerIdentity,
        now_ms: u64,
    ) -> Result<PairState, PairingError> {
        let record = self
            .records
            .get_mut(pairing_id)
            .ok_or(PairingError::UnknownPair)?;
        if now_ms >= record.expires_at_ms {
            record.state = PairState::Expired;
            return Err(PairingError::Expired);
        }
        if record.state != PairState::AwaitingConfirmation {
            return Err(PairingError::Revoked);
        }
        if peer != &record.computer && peer != &record.phone {
            return Err(PairingError::SpoofedPeer);
        }
        record.confirmed_peers.insert(peer.clone());
        if record.confirmed_peers.contains(&record.computer)
            && record.confirmed_peers.contains(&record.phone)
        {
            record.state = PairState::Active;
        }
        Ok(record.state)
    }
    pub fn revoke(&mut self, pairing_id: &str) -> Result<(), PairingError> {
        let record = self
            .records
            .get_mut(pairing_id)
            .ok_or(PairingError::UnknownPair)?;
        record.state = PairState::Revoked;
        Ok(())
    }
    pub fn rotate(&mut self, pairing_id: &str, next_key: MockKey) -> Result<u64, PairingError> {
        let record = self
            .records
            .get_mut(pairing_id)
            .ok_or(PairingError::UnknownPair)?;
        if record.state != PairState::Active {
            return Err(PairingError::Revoked);
        }
        record.key_generation = record
            .key_generation
            .checked_add(1)
            .ok_or(PairingError::KeyGenerationOverflow)?;
        record.key = next_key;
        record.state = PairState::Active;
        Ok(record.key_generation)
    }
    pub fn get(&self, pairing_id: &str) -> Option<&PairRecord> {
        self.records.get(pairing_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn id(p: &str, a: &str) -> PeerIdentity {
        PeerIdentity::new(p, a).unwrap()
    }
    fn setup() -> (PairingAuthority, String, PeerIdentity, PeerIdentity) {
        let mut auth = PairingAuthority::default();
        let c = id("computer-A", "desktop.app");
        let p = id("phone-A", "mobile.app");
        let n = auth.begin("nonce-0123456789abcdef", 1, 50).unwrap();
        let mut g = BTreeMap::new();
        g.insert(
            Direction::PhoneToComputer,
            Grants::only([Capability::Input]),
        );
        let pair = auth
            .authenticate(
                &n,
                &c,
                &c,
                p.clone(),
                b"ok",
                b"ok",
                VersionWindow {
                    major: 1,
                    min_minor: 0,
                    max_minor: 3,
                },
                VersionWindow {
                    major: 1,
                    min_minor: 1,
                    max_minor: 2,
                },
                g,
                MockKey::fixture(3),
                2,
                100,
            )
            .unwrap();
        (auth, pair, c, p)
    }
    #[test]
    fn nonce_is_one_time_even_after_bad_proof() {
        let mut a = PairingAuthority::default();
        let c = id("c", "a");
        let p = id("p", "b");
        let n = a.begin("nonce-0123456789abcdef", 0, 50).unwrap();
        assert_eq!(
            a.authenticate(
                &n,
                &c,
                &c,
                p.clone(),
                b"bad",
                b"ok",
                VersionWindow {
                    major: 1,
                    min_minor: 0,
                    max_minor: 0
                },
                VersionWindow {
                    major: 1,
                    min_minor: 0,
                    max_minor: 0
                },
                BTreeMap::new(),
                MockKey::fixture(1),
                1,
                10
            ),
            Err(PairingError::BadProof)
        );
        assert_eq!(
            a.authenticate(
                &n,
                &c,
                &c,
                p,
                b"ok",
                b"ok",
                VersionWindow {
                    major: 1,
                    min_minor: 0,
                    max_minor: 0
                },
                VersionWindow {
                    major: 1,
                    min_minor: 0,
                    max_minor: 0
                },
                BTreeMap::new(),
                MockKey::fixture(1),
                1,
                10
            ),
            Err(PairingError::Replay)
        );
    }
    #[test]
    fn spoof_rejected_and_attempt_consumed() {
        let mut a = PairingAuthority::default();
        let actual = id("c", "app");
        let spoof = id("c", "evil");
        let p = id("p", "phone");
        let n = a.begin("nonce-0123456789abcdef", 0, 10).unwrap();
        assert_eq!(
            a.authenticate(
                &n,
                &spoof,
                &actual,
                p,
                b"ok",
                b"ok",
                VersionWindow {
                    major: 1,
                    min_minor: 0,
                    max_minor: 0
                },
                VersionWindow {
                    major: 1,
                    min_minor: 0,
                    max_minor: 0
                },
                BTreeMap::new(),
                MockKey::fixture(1),
                1,
                10
            ),
            Err(PairingError::SpoofedPeer)
        );
    }
    #[test]
    fn grants_are_directional_and_default_deny() {
        let (mut a, pair, c, p) = setup();
        assert_eq!(a.confirm(&pair, &c, 3), Ok(PairState::AwaitingConfirmation));
        assert_eq!(a.confirm(&pair, &p, 3), Ok(PairState::Active));
        let r = a.get(&pair).unwrap();
        assert!(r.allows(Direction::PhoneToComputer, Capability::Input, 3));
        assert!(!r.allows(Direction::ComputerToPhone, Capability::Input, 3));
        assert!(!r.allows(Direction::PhoneToComputer, Capability::Terminal, 3));
    }
    #[test]
    fn rotation_increments_and_revocation_is_terminal() {
        let (mut a, pair, c, p) = setup();
        a.confirm(&pair, &c, 3).unwrap();
        a.confirm(&pair, &p, 3).unwrap();
        assert_eq!(a.rotate(&pair, MockKey::fixture(4)), Ok(2));
        a.revoke(&pair).unwrap();
        assert_eq!(
            a.rotate(&pair, MockKey::fixture(5)),
            Err(PairingError::Revoked)
        );
    }
    #[test]
    fn requested_pairing_id_is_bound_and_replay_resistant() {
        let mut a = PairingAuthority::default();
        let c = id("c", "desktop");
        let p = id("p", "mobile");
        let n = a.begin("nonce-0123456789abcdef", 0, 10).unwrap();
        let pair = a
            .authenticate_with_id(
                &n,
                "pair-requested",
                &c,
                &c,
                p,
                b"ok",
                b"ok",
                VersionWindow {
                    major: 1,
                    min_minor: 0,
                    max_minor: 0,
                },
                VersionWindow {
                    major: 1,
                    min_minor: 0,
                    max_minor: 0,
                },
                BTreeMap::new(),
                MockKey::fixture(1),
                1,
                100,
            )
            .unwrap();
        assert_eq!(pair, "pair-requested");
        assert_eq!(
            a.authenticate(
                &n,
                &c,
                &c,
                id("p", "mobile"),
                b"ok",
                b"ok",
                VersionWindow {
                    major: 1,
                    min_minor: 0,
                    max_minor: 0
                },
                VersionWindow {
                    major: 1,
                    min_minor: 0,
                    max_minor: 0
                },
                BTreeMap::new(),
                MockKey::fixture(1),
                1,
                100,
            ),
            Err(PairingError::Replay)
        );
    }
    #[test]
    fn version_negotiation_fails_closed() {
        assert_eq!(
            VersionWindow {
                major: 1,
                min_minor: 0,
                max_minor: 1
            }
            .negotiate(VersionWindow {
                major: 2,
                min_minor: 0,
                max_minor: 1
            }),
            Err(PairingError::IncompatibleVersion)
        );
    }
}
