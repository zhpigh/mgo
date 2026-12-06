//! Peer transport boundary.
//!
//! Two implementations live here:
//!
//! * [`FakeTransport`] is the deterministic in-memory fixture used by the
//!   existing cross-work-package tests. It never touches a socket.
//! * [`SocketTransport`] / [`SocketListener`] move real [`SealedFrame`] bytes
//!   over a real TCP socket. The listener binds `127.0.0.1:0` only; it never
//!   binds a public or wildcard address. `Binding::Loopback`,
//!   `Binding::SameHostUsb` and an exactly listed `Binding::TrustedLan` pair
//!   are accepted; every other binding is refused with
//!   [`TransportError::UnsupportedBinding`] before a socket is created.
//!
//! The `TrustedLan` path is policy-authorized but still loopback-backed. This
//! phase implements no listener reachable from another host, so a `TrustedLan`
//! frame flow proves the exact-pair authorization and framing, not off-host
//! reachability.
//!
//! # Cryptography
//!
//! [`MockCrypto`] is a deterministic XOR fixture and stays a fixture: it is
//! only for framing/pinning tests and is never the production path.
//! [`ChaCha20Poly1305Crypto`] is the production provider and uses the
//! `chacha20poly1305` crate, version 0.10.1, license `Apache-2.0 OR MIT`
//! (RustCrypto). It was chosen because it is a pure-Rust implementation of
//! RFC 8439 ChaCha20-Poly1305 with an independent NCC Group audit report and
//! no significant findings
//! (<https://research.nccgroup.com/2020/02/26/public-report-rustcrypto-aes-gcm-and-chacha20poly1305-implementation-review/>),
//! and because it adds no C or platform dependency. The crate is used only as
//! a normal dependency; no third-party source is copied into this tree.
//!
//! The real provider does not implement key agreement or a production key
//! store. Pairing still supplies the 32-byte key material through the crate's
//! fixture record; replacing that key lifecycle remains out of scope here.
mod aead;
mod socket;

pub use aead::ChaCha20Poly1305Crypto;
pub use socket::{SocketListener, SocketTransport};

use crate::pairing::{MockKey, PairRecord, PairState};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Binding {
    Loopback,
    SameHostUsb,
    TrustedLan { interface: String, trust_id: String },
    PublicInternet,
    Relay,
    CloudBroker,
    ArbitraryTunnel,
    Unknown,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BindingPolicy {
    pub allow_loopback: bool,
    pub allow_same_host_usb: bool,
    pub trusted_lan: Vec<(String, String)>,
}
impl Default for BindingPolicy {
    fn default() -> Self {
        Self {
            allow_loopback: true,
            allow_same_host_usb: true,
            trusted_lan: Vec::new(),
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransportError {
    UnsupportedBinding,
    IdentityMismatch,
    UnpinnedKey,
    KeyGenerationMismatch,
    AuthenticationFailed,
    CiphertextMalformed,
    /// The wire frame itself is malformed: a bad length prefix, a truncated
    /// payload, or an unparseable frame body. Never returned as a partial read.
    FrameMalformed,
    Disconnected,
}
impl BindingPolicy {
    pub fn approves(&self, binding: &Binding) -> Result<(), TransportError> {
        match binding {
            Binding::Loopback if self.allow_loopback => Ok(()),
            Binding::SameHostUsb if self.allow_same_host_usb => Ok(()),
            Binding::TrustedLan {
                interface,
                trust_id,
            } if self
                .trusted_lan
                .iter()
                .any(|(i, t)| i == interface && t == trust_id) =>
            {
                Ok(())
            }
            _ => Err(TransportError::UnsupportedBinding),
        }
    }
    pub fn pairing_approves(&self, binding: &Binding) -> Result<(), TransportError> {
        self.approves(binding)?;
        match binding {
            Binding::SameHostUsb | Binding::TrustedLan { .. } => Ok(()),
            _ => Err(TransportError::UnsupportedBinding),
        }
    }
}

/// Injectable crypto interface.
///
/// [`ChaCha20Poly1305Crypto`] is the production implementation.
/// [`MockCrypto`] is a deterministic fixture and is never the production path.
pub trait CryptoProvider: Send + Sync {
    fn seal(&self, key: &MockKey, generation: u64, plaintext: &[u8]) -> Vec<u8>;
    fn open(
        &self,
        key: &MockKey,
        generation: u64,
        ciphertext: &[u8],
    ) -> Result<Vec<u8>, TransportError>;
}
/// Deterministic XOR fixture with an 8-bit rolling tag. It exists solely to
/// test framing and pinning and must never protect real traffic.
#[derive(Clone, Copy, Debug, Default)]
pub struct MockCrypto;
impl CryptoProvider for MockCrypto {
    fn seal(&self, key: &MockKey, generation: u64, plaintext: &[u8]) -> Vec<u8> {
        let mut out = generation.to_be_bytes().to_vec();
        out.extend(
            plaintext
                .iter()
                .enumerate()
                .map(|(i, b)| b ^ key.bytes()[i % 32] ^ (generation as u8)),
        );
        let tag = out[8..].iter().fold(generation as u8, |acc, b| {
            acc.rotate_left(1) ^ b ^ key.bytes()[0]
        });
        out.push(tag);
        out
    }
    fn open(
        &self,
        key: &MockKey,
        generation: u64,
        ciphertext: &[u8],
    ) -> Result<Vec<u8>, TransportError> {
        if ciphertext.len() < 9
            || u64::from_be_bytes(
                ciphertext[..8]
                    .try_into()
                    .map_err(|_| TransportError::CiphertextMalformed)?,
            ) != generation
        {
            return Err(TransportError::KeyGenerationMismatch);
        }
        let (body, tag_bytes) = ciphertext[8..].split_at(ciphertext.len() - 9);
        let tag = body.iter().fold(generation as u8, |acc, b| {
            acc.rotate_left(1) ^ b ^ key.bytes()[0]
        });
        if tag_bytes.first().copied() != Some(tag) {
            return Err(TransportError::AuthenticationFailed);
        }
        Ok(body
            .iter()
            .enumerate()
            .map(|(i, b)| b ^ key.bytes()[i % 32] ^ (generation as u8))
            .collect())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyPin {
    pub pairing_id: String,
    pub peer_id: String,
    pub generation: u64,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SealedFrame {
    pub pairing_id: String,
    pub generation: u64,
    pub ciphertext: Vec<u8>,
}
pub struct SecureChannel<C: CryptoProvider> {
    crypto: C,
    pin: KeyPin,
}
impl<C: CryptoProvider> SecureChannel<C> {
    pub fn new(crypto: C, pairing_id: &str, peer_id: &str, generation: u64) -> Self {
        Self {
            crypto,
            pin: KeyPin {
                pairing_id: pairing_id.into(),
                peer_id: peer_id.into(),
                generation,
            },
        }
    }
    pub fn pin(&self) -> &KeyPin {
        &self.pin
    }
    pub fn seal(
        &self,
        pair: &PairRecord,
        peer_id: &str,
        bytes: &[u8],
        now_ms: u64,
    ) -> Result<SealedFrame, TransportError> {
        self.check(pair, peer_id, now_ms)?;
        Ok(SealedFrame {
            pairing_id: pair.pairing_id.clone(),
            generation: pair.key_generation,
            ciphertext: self.crypto.seal(pair.key(), pair.key_generation, bytes),
        })
    }
    pub fn open(
        &self,
        pair: &PairRecord,
        peer_id: &str,
        frame: &SealedFrame,
        now_ms: u64,
    ) -> Result<Vec<u8>, TransportError> {
        self.check(pair, peer_id, now_ms)?;
        if frame.pairing_id != pair.pairing_id || frame.generation != self.pin.generation {
            return Err(TransportError::KeyGenerationMismatch);
        }
        self.crypto
            .open(pair.key(), frame.generation, &frame.ciphertext)
    }
    fn check(&self, pair: &PairRecord, peer_id: &str, now_ms: u64) -> Result<(), TransportError> {
        if pair.state != PairState::Active || now_ms >= pair.expires_at_ms {
            return Err(TransportError::AuthenticationFailed);
        }
        if pair.pairing_id != self.pin.pairing_id || peer_id != self.pin.peer_id {
            return Err(TransportError::IdentityMismatch);
        }
        if pair.key_generation != self.pin.generation {
            return Err(TransportError::UnpinnedKey);
        }
        Ok(())
    }
}

/// Production channel constructor: injects the real ChaCha20-Poly1305 provider.
///
/// [`SecureChannel::new`] remains available so deterministic tests can inject
/// [`MockCrypto`]; production callers use this function and must not reach for
/// the fixture.
pub fn production_channel(
    pairing_id: &str,
    peer_id: &str,
    generation: u64,
) -> SecureChannel<ChaCha20Poly1305Crypto> {
    SecureChannel::new(ChaCha20Poly1305Crypto, pairing_id, peer_id, generation)
}

/// Transport trait carries opaque encrypted frames only.
///
/// Implementations are [`FakeTransport`] (deterministic fixture) and
/// [`SocketTransport`] (a real loopback socket).
pub trait PeerTransport: Send + Sync {
    fn binding(&self) -> &Binding;
    fn send(&mut self, frame: SealedFrame) -> Result<(), TransportError>;
    fn receive(&mut self) -> Result<Option<SealedFrame>, TransportError>;
}
pub struct FakeTransport {
    binding: Binding,
    frames: Vec<SealedFrame>,
    connected: bool,
}
impl FakeTransport {
    pub fn new(binding: Binding, policy: &BindingPolicy) -> Result<Self, TransportError> {
        policy.approves(&binding)?;
        Ok(Self {
            binding,
            frames: Vec::new(),
            connected: true,
        })
    }
    pub fn disconnect(&mut self) {
        self.connected = false;
    }
}
impl PeerTransport for FakeTransport {
    fn binding(&self) -> &Binding {
        &self.binding
    }
    fn send(&mut self, frame: SealedFrame) -> Result<(), TransportError> {
        if !self.connected {
            return Err(TransportError::Disconnected);
        }
        self.frames.push(frame);
        Ok(())
    }
    fn receive(&mut self) -> Result<Option<SealedFrame>, TransportError> {
        if !self.connected {
            return Err(TransportError::Disconnected);
        }
        if self.frames.is_empty() {
            Ok(None)
        } else {
            Ok(Some(self.frames.remove(0)))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pairing::{Direction, Grants, PairingAuthority, PeerIdentity, VersionWindow};
    use std::collections::BTreeMap;
    use std::io::Write;
    use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpStream};
    use std::sync::Mutex;
    use std::thread;
    use std::time::Duration;

    /// Socket tests observe process-wide bind/connect counters, so they must not
    /// overlap with each other under the workspace's parallel test threads.
    static SOCKET_TEST_LOCK: Mutex<()> = Mutex::new(());

    fn socket_test_guard() -> std::sync::MutexGuard<'static, ()> {
        SOCKET_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn loopback_addr() -> SocketAddr {
        SocketAddr::from((Ipv4Addr::LOCALHOST, 9))
    }

    fn raw_client_after_accept(
        listener: SocketListener,
        write: impl FnOnce(&mut TcpStream) + Send + 'static,
    ) -> SocketTransport {
        let addr = listener.local_addr().unwrap();
        let handle = thread::spawn(move || {
            let mut client = TcpStream::connect(addr).unwrap();
            write(&mut client);
            client.flush().unwrap();
        });
        let server = listener.accept().unwrap();
        server
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        handle.join().unwrap();
        server
    }

    #[test]
    fn real_aead_rejects_tampering_and_generation_replay() {
        let key = MockKey::fixture(42);
        let crypto = ChaCha20Poly1305Crypto::new();
        let sealed = crypto.seal(&key, 7, b"real plaintext");

        assert_ne!(sealed.as_slice(), b"real plaintext");
        assert_eq!(crypto.open(&key, 7, &sealed).unwrap(), b"real plaintext");

        let mut tampered = sealed.clone();
        *tampered.last_mut().unwrap() ^= 0x01;
        assert_eq!(
            crypto.open(&key, 7, &tampered),
            Err(TransportError::AuthenticationFailed)
        );

        assert_eq!(
            crypto.open(&key, 8, &sealed),
            Err(TransportError::KeyGenerationMismatch)
        );
        assert_eq!(
            crypto.open(&key, 7, &sealed[..7]),
            Err(TransportError::CiphertextMalformed)
        );
    }

    #[test]
    fn real_aead_samples_a_fresh_nonce_per_seal() {
        let key = MockKey::fixture(9);
        let crypto = ChaCha20Poly1305Crypto;
        let first = crypto.seal(&key, 1, b"same plaintext");
        let second = crypto.seal(&key, 1, b"same plaintext");
        assert_ne!(first, second);
        assert_eq!(crypto.open(&key, 1, &first).unwrap(), b"same plaintext");
        assert_eq!(crypto.open(&key, 1, &second).unwrap(), b"same plaintext");
    }

    #[test]
    fn production_channel_round_trips_with_real_aead() {
        let (authority, id, _computer, _phone) = active_pair();
        let record = authority.get(&id).unwrap();
        let sender = production_channel(&id, "phone", 1);
        let receiver = production_channel(&id, "phone", 1);
        let frame = sender.seal(record, "phone", b"aead frame", 3).unwrap();
        assert_eq!(
            receiver.open(record, "phone", &frame, 3).unwrap(),
            b"aead frame"
        );
    }

    #[test]
    fn real_socket_transport_round_trips_sealed_frames() {
        let _guard = socket_test_guard();
        let (authority, id, _computer, _phone) = active_pair();
        let record = authority.get(&id).unwrap();
        let policy = BindingPolicy::default();
        let listener = SocketListener::bind(Binding::SameHostUsb, &policy).unwrap();
        let addr = listener.local_addr().unwrap();
        assert!(addr.ip().is_loopback(), "listener must bind loopback");

        let sender = production_channel(&id, "phone", 1);
        let frame = sender
            .seal(record, "phone", b"cross-device control frame", 3)
            .unwrap();
        let handle = thread::spawn(move || {
            let mut client = SocketTransport::connect(Binding::SameHostUsb, &policy, addr).unwrap();
            client.send(frame).unwrap();
        });
        let mut server = listener.accept().unwrap();
        let received = server.receive().unwrap().expect("one sealed frame");
        let receiver = production_channel(&id, "phone", 1);
        assert_eq!(
            receiver.open(record, "phone", &received, 3).unwrap(),
            b"cross-device control frame"
        );
        handle.join().unwrap();
    }

    #[test]
    fn real_socket_transport_returns_none_only_on_clean_eof() {
        let _guard = socket_test_guard();
        let policy = BindingPolicy::default();
        let listener = SocketListener::bind(Binding::Loopback, &policy).unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = thread::spawn(move || {
            let client = TcpStream::connect(addr).unwrap();
            drop(client);
        });
        let mut server = listener.accept().unwrap();
        server
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        assert_eq!(server.receive(), Ok(None));
        handle.join().unwrap();
    }

    #[test]
    fn real_socket_transport_rejects_a_bad_length_prefix() {
        let _guard = socket_test_guard();
        let policy = BindingPolicy::default();
        let listener = SocketListener::bind(Binding::Loopback, &policy).unwrap();
        let mut server = raw_client_after_accept(listener, |client| {
            client.write_all(&1u32.to_be_bytes()).unwrap();
        });
        assert_eq!(server.receive(), Err(TransportError::FrameMalformed));
    }

    #[test]
    fn real_socket_transport_rejects_a_truncated_frame() {
        let _guard = socket_test_guard();
        let policy = BindingPolicy::default();
        let listener = SocketListener::bind(Binding::Loopback, &policy).unwrap();
        let mut server = raw_client_after_accept(listener, |client| {
            client.write_all(&20u32.to_be_bytes()).unwrap();
            client.write_all(&[1, 2, 3]).unwrap();
            client.shutdown(Shutdown::Write).unwrap();
        });
        assert_eq!(server.receive(), Err(TransportError::FrameMalformed));
    }

    #[test]
    fn unapproved_bindings_are_refused_before_any_socket_is_opened() {
        let _guard = socket_test_guard();
        let policy = BindingPolicy::default();
        let before_binds = super::socket::bind_attempts();
        let before_connects = super::socket::connect_attempts();
        for binding in [
            Binding::PublicInternet,
            Binding::Relay,
            Binding::CloudBroker,
            Binding::ArbitraryTunnel,
            Binding::Unknown,
            Binding::TrustedLan {
                interface: "en0".into(),
                trust_id: "home".into(),
            },
        ] {
            assert_eq!(
                SocketListener::bind(binding.clone(), &policy).err(),
                Some(TransportError::UnsupportedBinding)
            );
            assert_eq!(
                SocketTransport::connect(binding, &policy, loopback_addr()).err(),
                Some(TransportError::UnsupportedBinding)
            );
        }
        assert_eq!(super::socket::bind_attempts(), before_binds);
        assert_eq!(super::socket::connect_attempts(), before_connects);
    }

    #[test]
    fn real_transport_never_uses_an_off_loopback_address() {
        let _guard = socket_test_guard();
        let policy = BindingPolicy::default();
        let listener = SocketListener::bind(Binding::Loopback, &policy).unwrap();
        assert!(listener.local_addr().unwrap().ip().is_loopback());

        let before = super::socket::connect_attempts();
        let off_loopback = SocketAddr::from((Ipv4Addr::new(192, 0, 2, 1), 9));
        assert_eq!(
            SocketTransport::connect(Binding::Loopback, &policy, off_loopback).err(),
            Some(TransportError::UnsupportedBinding)
        );
        assert_eq!(super::socket::connect_attempts(), before);
    }

    #[test]
    fn trusted_lan_path_requires_the_exact_pair_and_round_trips() {
        let _guard = socket_test_guard();
        let binding = Binding::TrustedLan {
            interface: "en0".into(),
            trust_id: "home".into(),
        };
        let refused_before = super::socket::bind_attempts();
        assert_eq!(
            SocketListener::bind(binding.clone(), &BindingPolicy::default()).err(),
            Some(TransportError::UnsupportedBinding)
        );
        assert_eq!(super::socket::bind_attempts(), refused_before);

        let policy = BindingPolicy {
            trusted_lan: vec![("en0".into(), "home".into())],
            ..BindingPolicy::default()
        };
        let listener = SocketListener::bind(binding.clone(), &policy).unwrap();
        let addr = listener.local_addr().unwrap();
        assert!(addr.ip().is_loopback(), "TrustedLan stays loopback-backed");

        let (authority, id, _computer, _phone) = active_pair();
        let record = authority.get(&id).unwrap();
        let sender = production_channel(&id, "phone", 1);
        let frame = sender
            .seal(record, "phone", b"trusted-lan frame", 3)
            .unwrap();
        let handle = thread::spawn(move || {
            let mut client = SocketTransport::connect(binding, &policy, addr).unwrap();
            client.send(frame).unwrap();
        });
        let mut server = listener.accept().unwrap();
        let received = server.receive().unwrap().expect("one sealed frame");
        let receiver = production_channel(&id, "phone", 1);
        assert_eq!(
            receiver.open(record, "phone", &received, 3).unwrap(),
            b"trusted-lan frame"
        );
        handle.join().unwrap();
    }
    fn active_pair() -> (PairingAuthority, String, PeerIdentity, PeerIdentity) {
        let mut a = PairingAuthority::default();
        let c = PeerIdentity::new("computer", "desktop").unwrap();
        let p = PeerIdentity::new("phone", "mobile").unwrap();
        let n = a.begin("nonce-0123456789abcdef", 0, 20).unwrap();
        let id = a
            .authenticate(
                &n,
                &c,
                &c,
                p.clone(),
                b"p",
                b"p",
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
                BTreeMap::<Direction, Grants>::new(),
                MockKey::fixture(9),
                1,
                100,
            )
            .unwrap();
        a.confirm(&id, &c, 2).unwrap();
        a.confirm(&id, &p, 2).unwrap();
        (a, id, c, p)
    }
    #[test]
    fn unsupported_public_relay_and_cloud_fail_closed() {
        let policy = BindingPolicy::default();
        for b in [
            Binding::PublicInternet,
            Binding::Relay,
            Binding::CloudBroker,
            Binding::ArbitraryTunnel,
            Binding::Unknown,
        ] {
            assert_eq!(policy.approves(&b), Err(TransportError::UnsupportedBinding));
        }
    }
    #[test]
    fn only_explicit_trusted_lan_accepted() {
        let b = Binding::TrustedLan {
            interface: "en0".into(),
            trust_id: "home".into(),
        };
        assert!(BindingPolicy::default().approves(&b).is_err());
        let p = BindingPolicy {
            trusted_lan: vec![("en0".into(), "home".into())],
            ..BindingPolicy::default()
        };
        assert!(p.pairing_approves(&b).is_ok());
        assert!(p.pairing_approves(&Binding::Loopback).is_err());
    }
    #[test]
    fn pinning_rejects_identity_and_rotated_key() {
        let (mut a, id, c, p) = active_pair();
        let r = a.get(&id).unwrap();
        let chan = SecureChannel::new(MockCrypto, &id, "phone", 1);
        let frame = chan.seal(r, "phone", b"secret frame", 3).unwrap();
        assert_ne!(frame.ciphertext, b"secret frame");
        assert_eq!(chan.open(r, "phone", &frame, 3).unwrap(), b"secret frame");
        assert_eq!(
            chan.seal(r, "spoof", b"x", 3),
            Err(TransportError::IdentityMismatch)
        );
        assert_eq!(
            chan.seal(r, "phone", b"x", r.expires_at_ms),
            Err(TransportError::AuthenticationFailed)
        );
        a.rotate(&id, MockKey::fixture(10)).unwrap();
        assert_eq!(
            chan.seal(a.get(&id).unwrap(), "phone", b"x", 3),
            Err(TransportError::UnpinnedKey)
        );
        a.revoke(&id).unwrap();
        assert_eq!(
            chan.seal(a.get(&id).unwrap(), "phone", b"x", 3),
            Err(TransportError::AuthenticationFailed)
        );
        let _ = (c, p);
    }
}
