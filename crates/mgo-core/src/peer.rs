use crate::domain::{ErrorCode, Platform, hex_decode, hex_encode, now_ms, sha256_hex};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use std::collections::HashMap;
use std::sync::RwLock;
use subtle::ConstantTimeEq;
use uuid::Uuid;

type HmacSha256 = Hmac<Sha256>;

/// Explicit trust separation: `pairing != authorization`.
/// A newly paired peer enters `PairedUnauth` (discovery/observe only if permitted)
/// and MUST receive explicit control authorization before remote control is allowed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PeerTrustState {
    PendingConfirmation,
    PairedUnauth,
    Authorized,
    Revoked,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PeerChallenge {
    pub pairing_id: Uuid,
    pub peer_id: String,
    pub peer_name: String,
    pub base_url: String,
    pub platform: Platform,
    pub pairing_code: String,
    pub shared_key_hex: String,
    pub created_at_ms: u64,
    pub expires_at_ms: u64,
}

#[derive(Debug, Clone)]
pub struct PeerRecord {
    pub peer_id: String,
    pub peer_name: String,
    pub base_url: String,
    pub platform: Platform,
    pub state: PeerTrustState,
    pub shared_key: [u8; 32],
    pub scopes: Vec<String>,
    pub paired_at_ms: u64,
    pub authorized_at_ms: Option<u64>,
    pub revoked_at_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerPublicView {
    pub peer_id: String,
    pub peer_name: String,
    pub base_url: String,
    pub platform: Platform,
    pub state: PeerTrustState,
    pub scopes: Vec<String>,
    pub paired_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authorized_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revoked_at_ms: Option<u64>,
}

impl From<&PeerRecord> for PeerPublicView {
    fn from(r: &PeerRecord) -> Self {
        Self {
            peer_id: r.peer_id.clone(),
            peer_name: r.peer_name.clone(),
            base_url: r.base_url.clone(),
            platform: r.platform,
            state: r.state,
            scopes: r.scopes.clone(),
            paired_at_ms: r.paired_at_ms,
            authorized_at_ms: r.authorized_at_ms,
            revoked_at_ms: r.revoked_at_ms,
        }
    }
}

#[derive(Debug, Default)]
pub struct PeerRegistry {
    pending: RwLock<HashMap<Uuid, PeerChallenge>>,
    peers: RwLock<HashMap<String, PeerRecord>>,
    seen_nonces: RwLock<HashMap<(String, String), u64>>,
}

impl PeerRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Initiates a mutual pairing handshake and returns a one-time pairing code + shared key.
    pub fn init_pairing(
        &self,
        peer_id: Option<String>,
        peer_name: impl Into<String>,
        base_url: impl Into<String>,
        platform: Platform,
    ) -> PeerChallenge {
        let now = now_ms();
        let pairing_id = Uuid::new_v4();
        let peer_id = peer_id
            .unwrap_or_else(|| format!("peer-{}", &Uuid::new_v4().simple().to_string()[..8]));
        let seed_a = Uuid::new_v4();
        let seed_b = Uuid::new_v4();
        let mut key_material = Vec::with_capacity(32);
        key_material.extend_from_slice(seed_a.as_bytes());
        key_material.extend_from_slice(seed_b.as_bytes());
        let shared_key_hex = sha256_hex(&key_material);
        let code_num = u32::from_be_bytes([
            seed_a.as_bytes()[0],
            seed_a.as_bytes()[1],
            seed_a.as_bytes()[2],
            seed_a.as_bytes()[3],
        ]) % 1_000_000;
        let pairing_code = format!("{code_num:06}");

        let challenge = PeerChallenge {
            pairing_id,
            peer_id,
            peer_name: peer_name.into(),
            base_url: base_url.into(),
            platform,
            pairing_code,
            shared_key_hex,
            created_at_ms: now,
            expires_at_ms: now + 300_000,
        };
        self.pending
            .write()
            .expect("peer lock")
            .insert(pairing_id, challenge.clone());
        challenge
    }

    /// Confirms a pending pairing by verifying the one-time code.
    /// Enforces `pairing != authorization`: the peer enters `PairedUnauth` unless
    /// explicitly authorized afterwards via `authorize_peer`.
    pub fn confirm_pairing(
        &self,
        pairing_id: Uuid,
        code: &str,
    ) -> Result<PeerPublicView, (ErrorCode, String)> {
        let challenge = self
            .pending
            .write()
            .expect("peer lock")
            .remove(&pairing_id)
            .ok_or_else(|| {
                (
                    ErrorCode::NotFound,
                    "pairing challenge not found".to_string(),
                )
            })?;

        if now_ms() > challenge.expires_at_ms {
            return Err((
                ErrorCode::InvalidInput,
                "pairing challenge expired".to_string(),
            ));
        }
        let code_ok = challenge.pairing_code.len() == code.len()
            && bool::from(challenge.pairing_code.as_bytes().ct_eq(code.as_bytes()));
        if !code_ok {
            return Err((
                ErrorCode::PeerNotPaired,
                "pairing code mismatch".to_string(),
            ));
        }

        let key_bytes =
            hex_decode(&challenge.shared_key_hex).map_err(|e| (ErrorCode::Internal, e))?;
        let mut shared_key = [0u8; 32];
        shared_key.copy_from_slice(&key_bytes[..32]);

        let rec = PeerRecord {
            peer_id: challenge.peer_id.clone(),
            peer_name: challenge.peer_name,
            base_url: challenge.base_url,
            platform: challenge.platform,
            state: PeerTrustState::PairedUnauth,
            shared_key,
            scopes: vec!["observe".to_string()],
            paired_at_ms: now_ms(),
            authorized_at_ms: None,
            revoked_at_ms: None,
        };
        let view = PeerPublicView::from(&rec);
        self.peers
            .write()
            .expect("peer lock")
            .insert(challenge.peer_id, rec);
        Ok(view)
    }

    /// Registers the remote side of a mutually confirmed pairing using the negotiated key.
    pub fn register_confirmed_peer(
        &self,
        peer_id: impl Into<String>,
        peer_name: impl Into<String>,
        base_url: impl Into<String>,
        platform: Platform,
        shared_key_hex: &str,
        authorized: bool,
    ) -> Result<PeerPublicView, (ErrorCode, String)> {
        let key_bytes = hex_decode(shared_key_hex)
            .map_err(|e| (ErrorCode::InvalidInput, format!("invalid key hex: {e}")))?;
        if key_bytes.len() != 32 {
            return Err((
                ErrorCode::InvalidInput,
                "shared key must be 32 bytes".to_string(),
            ));
        }
        let mut shared_key = [0u8; 32];
        shared_key.copy_from_slice(&key_bytes);
        let now = now_ms();
        let peer_id = peer_id.into();
        let rec = PeerRecord {
            peer_id: peer_id.clone(),
            peer_name: peer_name.into(),
            base_url: base_url.into(),
            platform,
            state: if authorized {
                PeerTrustState::Authorized
            } else {
                PeerTrustState::PairedUnauth
            },
            shared_key,
            scopes: if authorized {
                vec!["observe".to_string(), "control".to_string()]
            } else {
                vec!["observe".to_string()]
            },
            paired_at_ms: now,
            authorized_at_ms: authorized.then_some(now),
            revoked_at_ms: None,
        };
        let view = PeerPublicView::from(&rec);
        self.peers.write().expect("peer lock").insert(peer_id, rec);
        Ok(view)
    }

    /// Explicit authorization step separate from pairing (`pairing != authorization`).
    pub fn authorize_peer(
        &self,
        peer_id: &str,
        scopes: Vec<String>,
    ) -> Result<PeerPublicView, (ErrorCode, String)> {
        let mut map = self.peers.write().expect("peer lock");
        let rec = map
            .get_mut(peer_id)
            .ok_or_else(|| (ErrorCode::PeerNotPaired, "peer is not paired".to_string()))?;
        if rec.state == PeerTrustState::Revoked {
            return Err((
                ErrorCode::PeerRevoked,
                "revoked peer cannot be re-authorized without new pairing".to_string(),
            ));
        }
        rec.state = PeerTrustState::Authorized;
        rec.scopes = if scopes.is_empty() {
            vec!["observe".to_string(), "control".to_string()]
        } else {
            scopes
        };
        rec.authorized_at_ms = Some(now_ms());
        Ok(PeerPublicView::from(&*rec))
    }

    /// Immediately revokes a peer; all subsequent remote calls fail closed.
    pub fn revoke_peer(&self, peer_id: &str) -> Result<PeerPublicView, (ErrorCode, String)> {
        let mut map = self.peers.write().expect("peer lock");
        let rec = map
            .get_mut(peer_id)
            .ok_or_else(|| (ErrorCode::NotFound, "peer not found".to_string()))?;
        rec.state = PeerTrustState::Revoked;
        rec.scopes.clear();
        rec.revoked_at_ms = Some(now_ms());
        Ok(PeerPublicView::from(&*rec))
    }

    pub fn list_peers(&self) -> Vec<PeerPublicView> {
        self.peers
            .read()
            .expect("peer lock")
            .values()
            .map(PeerPublicView::from)
            .collect()
    }

    pub fn get_record(&self, peer_id: &str) -> Option<PeerRecord> {
        self.peers.read().expect("peer lock").get(peer_id).cloned()
    }

    pub fn active_records(&self) -> Vec<PeerRecord> {
        self.peers
            .read()
            .expect("peer lock")
            .values()
            .filter(|r| {
                matches!(
                    r.state,
                    PeerTrustState::PairedUnauth | PeerTrustState::Authorized
                )
            })
            .cloned()
            .collect()
    }

    /// Verifies an incoming HMAC-SHA256 authenticated peer request and checks required scope.
    #[allow(clippy::too_many_arguments)]
    pub fn verify_authenticated_request(
        &self,
        peer_id: &str,
        timestamp_ms: u64,
        nonce: &str,
        method: &str,
        path: &str,
        body: &[u8],
        signature_hex: &str,
        require_control: bool,
    ) -> Result<PeerPublicView, (ErrorCode, String)> {
        let rec = self
            .get_record(peer_id)
            .ok_or_else(|| (ErrorCode::PeerNotPaired, "unknown peer_id".to_string()))?;

        match rec.state {
            PeerTrustState::Revoked => {
                return Err((ErrorCode::PeerRevoked, "peer has been revoked".to_string()));
            }
            PeerTrustState::PendingConfirmation => {
                return Err((
                    ErrorCode::PeerNotPaired,
                    "peer pairing not confirmed".to_string(),
                ));
            }
            PeerTrustState::PairedUnauth if require_control => {
                return Err((
                    ErrorCode::PeerNotAuthorized,
                    "peer is paired but NOT authorized for control (pairing != authorization)"
                        .to_string(),
                ));
            }
            PeerTrustState::Authorized
                if require_control && !rec.scopes.iter().any(|s| s == "control") =>
            {
                return Err((
                    ErrorCode::PeerNotAuthorized,
                    "peer lacks control scope".to_string(),
                ));
            }
            _ => {}
        }

        // Replay window check (60 seconds).
        let now = now_ms();
        if now.abs_diff(timestamp_ms) > 60_000 {
            return Err((
                ErrorCode::PeerNotAuthorized,
                "peer request timestamp outside replay window".to_string(),
            ));
        }

        let expected = sign_peer_request(&rec.shared_key, timestamp_ms, nonce, method, path, body);
        let ok = expected.len() == signature_hex.len()
            && bool::from(expected.as_bytes().ct_eq(signature_hex.as_bytes()));
        if !ok {
            return Err((
                ErrorCode::PeerNotAuthorized,
                "invalid peer HMAC signature".to_string(),
            ));
        }

        // 60-second nonce replay cache (prunes expired entries, rejects duplicate nonces).
        {
            let mut cache = self.seen_nonces.write().expect("nonce lock");
            cache.retain(|_, seen_ts| now.saturating_sub(*seen_ts) <= 60_000);
            let key = (peer_id.to_string(), nonce.to_string());
            if cache.contains_key(&key) {
                return Err((
                    ErrorCode::PeerNotAuthorized,
                    "replayed peer request nonce rejected".to_string(),
                ));
            }
            cache.insert(key, now);
        }

        Ok(PeerPublicView::from(&rec))
    }
}

pub fn sign_peer_request(
    shared_key: &[u8; 32],
    timestamp_ms: u64,
    nonce: &str,
    method: &str,
    path: &str,
    body: &[u8],
) -> String {
    let mut mac = <HmacSha256 as Mac>::new_from_slice(shared_key).expect("hmac key size");
    mac.update(timestamp_ms.to_string().as_bytes());
    mac.update(b"|");
    mac.update(nonce.as_bytes());
    mac.update(b"|");
    mac.update(method.as_bytes());
    mac.update(b"|");
    mac.update(path.as_bytes());
    mac.update(b"|");
    mac.update(body);
    hex_encode(&mac.finalize().into_bytes())
}

/// ChaCha20-Poly1305 AEAD envelope encryption for sensitive peer payloads.
pub fn seal_peer_envelope(
    shared_key: &[u8; 32],
    nonce12: &[u8; 12],
    aad: &[u8],
    plaintext: &[u8],
) -> Result<Vec<u8>, String> {
    let cipher = ChaCha20Poly1305::new(Key::from_slice(shared_key));
    cipher
        .encrypt(
            Nonce::from_slice(nonce12),
            Payload {
                msg: plaintext,
                aad,
            },
        )
        .map_err(|_| "aead seal failed".to_string())
}

pub fn open_peer_envelope(
    shared_key: &[u8; 32],
    nonce12: &[u8; 12],
    aad: &[u8],
    ciphertext: &[u8],
) -> Result<Vec<u8>, String> {
    let cipher = ChaCha20Poly1305::new(Key::from_slice(shared_key));
    cipher
        .decrypt(
            Nonce::from_slice(nonce12),
            Payload {
                msg: ciphertext,
                aad,
            },
        )
        .map_err(|_| "aead open failed".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairing_is_not_authorization_and_revocation_drops_control() {
        let reg = PeerRegistry::new();
        let ch = reg.init_pairing(
            Some("peer-remote-1".into()),
            "remote-mac",
            "http://127.0.0.1:17321",
            Platform::Macos,
        );

        // Confirm enters PairedUnauth
        let view = reg
            .confirm_pairing(ch.pairing_id, &ch.pairing_code)
            .unwrap();
        assert_eq!(view.state, PeerTrustState::PairedUnauth);

        let rec = reg.get_record(&ch.peer_id).unwrap();
        let ts = now_ms();
        let sig = sign_peer_request(
            &rec.shared_key,
            ts,
            "n1",
            "POST",
            "/api/v2/peer/remote/action",
            b"{}",
        );

        // Observe allowed, control rejected before explicit authorization
        assert!(
            reg.verify_authenticated_request(
                &ch.peer_id,
                ts,
                "n1",
                "POST",
                "/api/v2/peer/remote/action",
                b"{}",
                &sig,
                false
            )
            .is_ok()
        );
        assert_eq!(
            reg.verify_authenticated_request(
                &ch.peer_id,
                ts,
                "n1",
                "POST",
                "/api/v2/peer/remote/action",
                b"{}",
                &sig,
                true
            )
            .unwrap_err()
            .0,
            ErrorCode::PeerNotAuthorized
        );

        // Explicit authorization grants control
        let auth = reg
            .authorize_peer(&ch.peer_id, vec!["observe".into(), "control".into()])
            .unwrap();
        assert_eq!(auth.state, PeerTrustState::Authorized);
        let sig2 = sign_peer_request(
            &rec.shared_key,
            ts,
            "n2",
            "POST",
            "/api/v2/peer/remote/action",
            b"{}",
        );
        assert!(
            reg.verify_authenticated_request(
                &ch.peer_id,
                ts,
                "n2",
                "POST",
                "/api/v2/peer/remote/action",
                b"{}",
                &sig2,
                true
            )
            .is_ok()
        );
        // Replaying the same nonce within 60s MUST fail closed
        assert_eq!(
            reg.verify_authenticated_request(
                &ch.peer_id,
                ts,
                "n2",
                "POST",
                "/api/v2/peer/remote/action",
                b"{}",
                &sig2,
                true
            )
            .unwrap_err()
            .0,
            ErrorCode::PeerNotAuthorized
        );

        // Revocation immediately drops control
        reg.revoke_peer(&ch.peer_id).unwrap();
        let sig3 = sign_peer_request(
            &rec.shared_key,
            ts,
            "n3",
            "POST",
            "/api/v2/peer/remote/action",
            b"{}",
        );
        assert_eq!(
            reg.verify_authenticated_request(
                &ch.peer_id,
                ts,
                "n3",
                "POST",
                "/api/v2/peer/remote/action",
                b"{}",
                &sig3,
                true
            )
            .unwrap_err()
            .0,
            ErrorCode::PeerRevoked
        );
    }

    #[test]
    fn chacha20_poly1305_envelope_roundtrip() {
        let key = [7u8; 32];
        let nonce = [3u8; 12];
        let ct = seal_peer_envelope(&key, &nonce, b"aad", b"hello-peer").unwrap();
        let pt = open_peer_envelope(&key, &nonce, b"aad", &ct).unwrap();
        assert_eq!(pt, b"hello-peer");
        assert!(open_peer_envelope(&key, &nonce, b"wrong-aad", &ct).is_err());
    }
}
