//! Local-only transport boundary. This crate declares approved bindings and mock
//! channels; it creates no listener and performs no real network I/O.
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

/// Injectable crypto interface. A real implementation must be audited; this
/// deterministic XOR fixture exists solely to test channel framing and pinning.
pub trait CryptoProvider: Send + Sync {
    fn seal(&self, key: &MockKey, generation: u64, plaintext: &[u8]) -> Vec<u8>;
    fn open(
        &self,
        key: &MockKey,
        generation: u64,
        ciphertext: &[u8],
    ) -> Result<Vec<u8>, TransportError>;
}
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

/// Transport trait carries opaque encrypted frames only. Implementations used in
/// this phase are deterministic in-memory fakes, never socket/device listeners.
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
