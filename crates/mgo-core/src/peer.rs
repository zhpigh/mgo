use crate::domain::{ErrorCode, Platform, hex_decode, hex_encode, now_ms, sha256_hex};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::sync::RwLock;
use subtle::ConstantTimeEq;
use tokio::sync::broadcast;
use uuid::Uuid;
use x25519_dalek::{PublicKey as X25519PublicKey, StaticSecret as X25519StaticSecret};

type HmacSha256 = Hmac<Sha256>;

/// Peer mesh protocol version advertised in LAN beacons and handshakes.
pub const PEER_PROTOCOL_VERSION: u32 = 2;

/// Default IPv4 local multicast group for install-and-auto-discover LAN beacons.
pub const LAN_DISCOVERY_MULTICAST_ADDR: Ipv4Addr = Ipv4Addr::new(239, 255, 173, 20);

/// Default UDP port for install-and-auto-discover LAN beacons.
pub const LAN_DISCOVERY_PORT: u16 = 17321;

/// Short TTL (120 seconds) for 6-digit mutual-consent pairing challenges.
pub const PAIRING_TTL_MS: u64 = 120_000;

/// Maximum allowed clock skew for incoming LAN discovery beacons (30 seconds).
pub const BEACON_MAX_CLOCK_SKEW_MS: u64 = 30_000;

/// Default staleness window for discovered LAN peers (15 seconds).
pub const DEFAULT_DISCOVERY_STALE_TTL_MS: u64 = 15_000;

/// Explicit trust separation: `pairing != authorization`.
/// A newly paired peer enters `PairedUnauth` (ZERO observe/stream/audit/control permissions)
/// and MUST receive explicit authorization with matching scopes before observe, live mirror,
/// audit, or remote control is allowed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PeerTrustState {
    PendingConfirmation,
    PairedUnauth,
    Authorized,
    Revoked,
}

/// Required authorization scope for incoming peer mesh requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeerAccessScope {
    /// Device descriptor discovery metadata only (no screenshots, UI tree, audit, or control).
    Discovery,
    /// Read-only observation, screenshots, UI tree, live mirror video stream, and audit logs.
    /// Requires `PeerTrustState::Authorized` AND explicit `"observe"` scope.
    Observe,
    /// Active remote device control.
    /// Requires `PeerTrustState::Authorized` AND explicit `"control"` scope.
    Control,
}

/// Minimal Ed25519-signed UDP LAN discovery beacon broadcast by an `mgo` node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeBeacon {
    pub node_id: String,
    pub display_name: String,
    pub platform: Platform,
    pub peer_addr: String,
    pub protocol_version: u32,
    pub ts_ms: u64,
    pub identity_pubkey_hex: String,
    pub signature_hex: String,
}

impl NodeBeacon {
    pub fn canonical_payload(&self) -> String {
        let plat = serde_json::to_string(&self.platform).unwrap_or_else(|_| "\"linux\"".into());
        format!(
            "mgo-beacon-v{}|{}|{}|{}|{}|{}",
            self.protocol_version,
            self.node_id,
            self.display_name,
            plat.trim_matches('"'),
            self.peer_addr,
            self.ts_ms
        )
    }

    pub fn verify(&self, now: u64) -> Result<(), String> {
        if self.protocol_version != PEER_PROTOCOL_VERSION {
            return Err(format!(
                "unsupported beacon protocol_version {}",
                self.protocol_version
            ));
        }
        if self.node_id.is_empty() || self.peer_addr.is_empty() {
            return Err("beacon missing node_id or peer_addr".to_string());
        }
        if now.abs_diff(self.ts_ms) > BEACON_MAX_CLOCK_SKEW_MS {
            return Err("beacon timestamp outside skew window".to_string());
        }
        verify_ed25519_hex(
            &self.identity_pubkey_hex,
            self.canonical_payload().as_bytes(),
            &self.signature_hex,
        )
    }
}

/// A recently discovered LAN peer reported by `GET /api/v2/peer/discovered`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredPeer {
    pub node_id: String,
    pub display_name: String,
    pub platform: Platform,
    pub peer_addr: String,
    pub protocol_version: u32,
    pub identity_pubkey_hex: String,
    pub last_seen_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_addr: Option<String>,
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
    /// Ephemeral X25519 public key (32 bytes, hex) for mutual Diffie-Hellman key agreement.
    pub ephemeral_x25519_pubkey_hex: String,
    /// Node Ed25519 identity public key (32 bytes, hex) authenticating this challenge.
    pub identity_pubkey_hex: String,
    /// Ed25519 signature (64 bytes, hex) over the pairing challenge metadata & ephemeral key.
    pub challenge_signature_hex: String,
    pub created_at_ms: u64,
    pub expires_at_ms: u64,
}

impl PeerChallenge {
    pub fn canonical_challenge_payload(
        pairing_id: Uuid,
        peer_id: &str,
        ephemeral_x25519_pubkey_hex: &str,
        expires_at_ms: u64,
    ) -> String {
        format!(
            "mgo-pair-v{PEER_PROTOCOL_VERSION}|{pairing_id}|{peer_id}|{ephemeral_x25519_pubkey_hex}|{expires_at_ms}"
        )
    }

    /// Verifies the Ed25519 signature authenticating the challenge's ephemeral X25519 public key.
    pub fn verify_signature(&self) -> Result<(), String> {
        let msg = Self::canonical_challenge_payload(
            self.pairing_id,
            &self.peer_id,
            &self.ephemeral_x25519_pubkey_hex,
            self.expires_at_ms,
        );
        verify_ed25519_hex(
            &self.identity_pubkey_hex,
            msg.as_bytes(),
            &self.challenge_signature_hex,
        )
    }
}

/// Optional X25519/Ed25519 key-exchange parameters supplied by a remote node on `POST /api/v2/peer/pair/confirm`.
#[derive(Debug, Clone, Default)]
pub struct PairConfirmOptions {
    pub remote_x25519_pubkey_hex: Option<String>,
    pub remote_identity_pubkey_hex: Option<String>,
    pub remote_peer_id: Option<String>,
    pub remote_peer_name: Option<String>,
    pub remote_base_url: Option<String>,
    pub remote_platform: Option<Platform>,
}

#[derive(Debug, Clone)]
struct PendingChallenge {
    challenge: PeerChallenge,
    ephemeral_x25519_secret: [u8; 32],
}

#[derive(Debug, Clone)]
pub struct PeerRecord {
    pub peer_id: String,
    pub peer_name: String,
    pub base_url: String,
    pub platform: Platform,
    pub state: PeerTrustState,
    pub shared_key: [u8; 32],
    pub identity_pubkey_hex: Option<String>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity_pubkey_hex: Option<String>,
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
            identity_pubkey_hex: r.identity_pubkey_hex.clone(),
            scopes: r.scopes.clone(),
            paired_at_ms: r.paired_at_ms,
            authorized_at_ms: r.authorized_at_ms,
            revoked_at_ms: r.revoked_at_ms,
        }
    }
}

/// Generates 32 OS-CSPRNG bytes using three independent UUIDv4 draws mixed with SHA-256.
pub fn random_bytes_32() -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(Uuid::new_v4().as_bytes());
    hasher.update(Uuid::new_v4().as_bytes());
    hasher.update(Uuid::new_v4().as_bytes());
    hasher.finalize().into()
}

/// Generates an ephemeral X25519 keypair, returning `(secret_bytes, pubkey_hex)`.
pub fn generate_x25519_keypair() -> ([u8; 32], String) {
    let secret_bytes = random_bytes_32();
    let secret = X25519StaticSecret::from(secret_bytes);
    let pubkey = X25519PublicKey::from(&secret);
    (secret_bytes, hex_encode(pubkey.as_bytes()))
}

/// Performs X25519 Diffie-Hellman key agreement and binds the derived 32-byte symmetric key
/// to both the pairing session ID and the 6-digit mutual-consent pairing code.
pub fn derive_x25519_shared_key(
    local_secret_bytes: &[u8; 32],
    remote_pubkey_hex: &str,
    pairing_id: Uuid,
    pairing_code: &str,
) -> Result<[u8; 32], (ErrorCode, String)> {
    let pk_vec = hex_decode(remote_pubkey_hex).map_err(|e| {
        (
            ErrorCode::InvalidInput,
            format!("invalid remote_x25519_pubkey_hex: {e}"),
        )
    })?;
    if pk_vec.len() != 32 {
        return Err((
            ErrorCode::InvalidInput,
            "remote_x25519_pubkey_hex must be 32 bytes".to_string(),
        ));
    }
    let mut pk_arr = [0u8; 32];
    pk_arr.copy_from_slice(&pk_vec);
    let local = X25519StaticSecret::from(*local_secret_bytes);
    let remote = X25519PublicKey::from(pk_arr);
    let shared = local.diffie_hellman(&remote);
    if shared.as_bytes().iter().all(|&b| b == 0) {
        return Err((
            ErrorCode::InvalidInput,
            "low-order X25519 public key rejected".to_string(),
        ));
    }
    let mut hasher = Sha256::new();
    hasher.update(b"mgo-peer-v2-x25519|");
    hasher.update(shared.as_bytes());
    hasher.update(b"|");
    hasher.update(pairing_id.to_string().as_bytes());
    hasher.update(b"|");
    hasher.update(pairing_code.as_bytes());
    Ok(hasher.finalize().into())
}

fn verify_ed25519_hex(pubkey_hex: &str, message: &[u8], sig_hex: &str) -> Result<(), String> {
    let pk_bytes = hex_decode(pubkey_hex).map_err(|e| format!("invalid identity pubkey: {e}"))?;
    let pk_arr: [u8; 32] = pk_bytes
        .try_into()
        .map_err(|_| "identity pubkey must be 32 bytes".to_string())?;
    let verifying =
        VerifyingKey::from_bytes(&pk_arr).map_err(|e| format!("invalid Ed25519 pubkey: {e}"))?;

    let sig_bytes = hex_decode(sig_hex).map_err(|e| format!("invalid signature hex: {e}"))?;
    let sig_arr: [u8; 64] = sig_bytes
        .try_into()
        .map_err(|_| "Ed25519 signature must be 64 bytes".to_string())?;
    let sig = Signature::from_bytes(&sig_arr);
    verifying
        .verify(message, &sig)
        .map_err(|_| "Ed25519 signature verification failed".to_string())
}

#[derive(Debug)]
pub struct PeerRegistry {
    identity_key: SigningKey,
    pending: RwLock<HashMap<Uuid, PendingChallenge>>,
    peers: RwLock<HashMap<String, PeerRecord>>,
    discovered: RwLock<HashMap<String, DiscoveredPeer>>,
    seen_nonces: RwLock<HashMap<(String, String), u64>>,
    revocation_tx: broadcast::Sender<String>,
}

impl Default for PeerRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl PeerRegistry {
    pub fn new() -> Self {
        let identity_key = SigningKey::from_bytes(&random_bytes_32());
        let (revocation_tx, _) = broadcast::channel(64);
        Self {
            identity_key,
            pending: RwLock::new(HashMap::new()),
            peers: RwLock::new(HashMap::new()),
            discovered: RwLock::new(HashMap::new()),
            seen_nonces: RwLock::new(HashMap::new()),
            revocation_tx,
        }
    }

    pub fn identity_pubkey_hex(&self) -> String {
        hex_encode(self.identity_key.verifying_key().as_bytes())
    }

    /// Signs a minimal LAN auto-discovery beacon for this node.
    pub fn sign_beacon(
        &self,
        node_id: impl Into<String>,
        display_name: impl Into<String>,
        platform: Platform,
        peer_addr: impl Into<String>,
    ) -> NodeBeacon {
        let mut beacon = NodeBeacon {
            node_id: node_id.into(),
            display_name: display_name.into(),
            platform,
            peer_addr: peer_addr.into(),
            protocol_version: PEER_PROTOCOL_VERSION,
            ts_ms: now_ms(),
            identity_pubkey_hex: self.identity_pubkey_hex(),
            signature_hex: String::new(),
        };
        let sig = self
            .identity_key
            .sign(beacon.canonical_payload().as_bytes());
        beacon.signature_hex = hex_encode(&sig.to_bytes());
        beacon
    }

    /// Verifies and records an incoming LAN discovery beacon.
    /// Returns `Ok(false)` when ignoring our own node's beacon.
    pub fn record_discovered_beacon(
        &self,
        local_node_id: &str,
        beacon: NodeBeacon,
        source_addr: Option<String>,
    ) -> Result<bool, String> {
        let now = now_ms();
        beacon.verify(now)?;
        if beacon.node_id == local_node_id {
            return Ok(false);
        }
        let entry = DiscoveredPeer {
            node_id: beacon.node_id.clone(),
            display_name: beacon.display_name,
            platform: beacon.platform,
            peer_addr: beacon.peer_addr,
            protocol_version: beacon.protocol_version,
            identity_pubkey_hex: beacon.identity_pubkey_hex,
            last_seen_ms: now,
            source_addr,
        };
        self.discovered
            .write()
            .expect("discovered lock")
            .insert(beacon.node_id, entry);
        Ok(true)
    }

    /// Lists non-stale discovered LAN peers sorted deterministically by `node_id`.
    pub fn list_discovered(&self, stale_ttl_ms: u64) -> Vec<DiscoveredPeer> {
        let now = now_ms();
        let mut map = self.discovered.write().expect("discovered lock");
        map.retain(|_, peer| now.saturating_sub(peer.last_seen_ms) <= stale_ttl_ms);
        let mut list: Vec<DiscoveredPeer> = map.values().cloned().collect();
        list.sort_by(|a, b| a.node_id.cmp(&b.node_id));
        list
    }

    /// Subscribes to immediate revocation notifications (used to kill active remote streams in 0ms).
    pub fn subscribe_revocations(&self) -> broadcast::Receiver<String> {
        self.revocation_tx.subscribe()
    }

    pub fn is_revoked(&self, peer_id: &str) -> bool {
        self.peers
            .read()
            .expect("peer lock")
            .get(peer_id)
            .is_some_and(|r| r.state == PeerTrustState::Revoked)
    }

    /// Initiates a mutual-consent 6-digit pairing handshake (120s TTL) with an ephemeral
    /// X25519 public key signed by this node's Ed25519 identity key.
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
        let key_material = random_bytes_32();
        let shared_key_hex = sha256_hex(&key_material);
        let code_seed = random_bytes_32();
        let code_num = u32::from_be_bytes([code_seed[0], code_seed[1], code_seed[2], code_seed[3]])
            % 1_000_000;
        let pairing_code = format!("{code_num:06}");

        let (ephemeral_x25519_secret, ephemeral_x25519_pubkey_hex) = generate_x25519_keypair();
        let expires_at_ms = now + PAIRING_TTL_MS;
        let identity_pubkey_hex = self.identity_pubkey_hex();
        let canonical = PeerChallenge::canonical_challenge_payload(
            pairing_id,
            &peer_id,
            &ephemeral_x25519_pubkey_hex,
            expires_at_ms,
        );
        let challenge_sig = self.identity_key.sign(canonical.as_bytes());
        let challenge_signature_hex = hex_encode(&challenge_sig.to_bytes());

        let challenge = PeerChallenge {
            pairing_id,
            peer_id,
            peer_name: peer_name.into(),
            base_url: base_url.into(),
            platform,
            pairing_code,
            shared_key_hex,
            ephemeral_x25519_pubkey_hex,
            identity_pubkey_hex,
            challenge_signature_hex,
            created_at_ms: now,
            expires_at_ms,
        };
        self.pending.write().expect("peer lock").insert(
            pairing_id,
            PendingChallenge {
                challenge: challenge.clone(),
                ephemeral_x25519_secret,
            },
        );
        challenge
    }

    /// Confirms a pending pairing by verifying the one-time 6-digit code.
    /// Enforces `pairing != authorization`: the peer enters `PairedUnauth` (ZERO control).
    pub fn confirm_pairing(
        &self,
        pairing_id: Uuid,
        code: &str,
    ) -> Result<PeerPublicView, (ErrorCode, String)> {
        self.confirm_pairing_with_options(pairing_id, code, PairConfirmOptions::default())
    }

    /// Confirms a pending pairing with optional X25519/Ed25519 remote key exchange.
    /// When `remote_x25519_pubkey_hex` is supplied, the 32-byte shared key is derived via
    /// X25519 Diffie-Hellman bound to `(pairing_id, code)` without transmitting the key over the wire.
    pub fn confirm_pairing_with_options(
        &self,
        pairing_id: Uuid,
        code: &str,
        opts: PairConfirmOptions,
    ) -> Result<PeerPublicView, (ErrorCode, String)> {
        let pending = self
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
        let challenge = pending.challenge;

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

        let shared_key = if let Some(remote_pk_hex) = opts.remote_x25519_pubkey_hex.as_deref() {
            derive_x25519_shared_key(
                &pending.ephemeral_x25519_secret,
                remote_pk_hex,
                pairing_id,
                code,
            )?
        } else {
            let key_bytes =
                hex_decode(&challenge.shared_key_hex).map_err(|e| (ErrorCode::Internal, e))?;
            let mut key = [0u8; 32];
            key.copy_from_slice(&key_bytes[..32]);
            key
        };

        let peer_id = opts.remote_peer_id.unwrap_or(challenge.peer_id);
        let peer_name = opts.remote_peer_name.unwrap_or(challenge.peer_name);
        let base_url = opts.remote_base_url.unwrap_or(challenge.base_url);
        let platform = opts.remote_platform.unwrap_or(challenge.platform);

        let rec = PeerRecord {
            peer_id: peer_id.clone(),
            peer_name,
            base_url,
            platform,
            state: PeerTrustState::PairedUnauth,
            shared_key,
            identity_pubkey_hex: opts.remote_identity_pubkey_hex,
            scopes: Vec::new(),
            paired_at_ms: now_ms(),
            authorized_at_ms: None,
            revoked_at_ms: None,
        };
        let view = PeerPublicView::from(&rec);
        self.peers.write().expect("peer lock").insert(peer_id, rec);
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
            identity_pubkey_hex: None,
            scopes: if authorized {
                vec!["observe".to_string(), "control".to_string()]
            } else {
                Vec::new()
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

    /// Immediately revokes a peer; all subsequent remote calls fail closed and active
    /// remote video streams receive an immediate revocation broadcast.
    pub fn revoke_peer(&self, peer_id: &str) -> Result<PeerPublicView, (ErrorCode, String)> {
        let view = {
            let mut map = self.peers.write().expect("peer lock");
            let rec = map
                .get_mut(peer_id)
                .ok_or_else(|| (ErrorCode::NotFound, "peer not found".to_string()))?;
            rec.state = PeerTrustState::Revoked;
            rec.scopes.clear();
            rec.revoked_at_ms = Some(now_ms());
            PeerPublicView::from(&*rec)
        };
        let _ = self.revocation_tx.send(peer_id.to_string());
        Ok(view)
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

    /// Verifies an incoming HMAC-SHA256 authenticated peer request and enforces
    /// `pairing != authorization` for the requested `PeerAccessScope`.
    #[allow(clippy::too_many_arguments)]
    pub fn verify_authenticated_request_for_scope(
        &self,
        peer_id: &str,
        timestamp_ms: u64,
        nonce: &str,
        method: &str,
        path: &str,
        body: &[u8],
        signature_hex: &str,
        required_scope: PeerAccessScope,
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
            PeerTrustState::PairedUnauth => match required_scope {
                PeerAccessScope::Discovery => {}
                PeerAccessScope::Observe => {
                    return Err((
                        ErrorCode::PeerNotAuthorized,
                        "peer is paired but NOT authorized for observe/stream/audit (pairing != authorization)"
                            .to_string(),
                    ));
                }
                PeerAccessScope::Control => {
                    return Err((
                        ErrorCode::PeerNotAuthorized,
                        "peer is paired but NOT authorized for control (pairing != authorization)"
                            .to_string(),
                    ));
                }
            },
            PeerTrustState::Authorized => match required_scope {
                PeerAccessScope::Discovery => {}
                PeerAccessScope::Observe if !rec.scopes.iter().any(|s| s == "observe") => {
                    return Err((
                        ErrorCode::PeerNotAuthorized,
                        "peer lacks observe scope".to_string(),
                    ));
                }
                PeerAccessScope::Control if !rec.scopes.iter().any(|s| s == "control") => {
                    return Err((
                        ErrorCode::PeerNotAuthorized,
                        "peer lacks control scope".to_string(),
                    ));
                }
                _ => {}
            },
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

    /// Verifies an incoming HMAC-SHA256 authenticated peer request (`require_control = false`
    /// requires `PeerAccessScope::Observe`; `require_control = true` requires `PeerAccessScope::Control`).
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
        let scope = if require_control {
            PeerAccessScope::Control
        } else {
            PeerAccessScope::Observe
        };
        self.verify_authenticated_request_for_scope(
            peer_id,
            timestamp_ms,
            nonce,
            method,
            path,
            body,
            signature_hex,
            scope,
        )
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

/// ChaCha20-Poly1305 AEAD envelope encryption for sensitive peer payloads (including live mirror frames).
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
        assert_eq!(ch.expires_at_ms - ch.created_at_ms, PAIRING_TTL_MS);
        assert_eq!(ch.pairing_code.len(), 6);
        assert!(ch.verify_signature().is_ok());

        // Confirm enters PairedUnauth with ZERO scopes
        let view = reg
            .confirm_pairing(ch.pairing_id, &ch.pairing_code)
            .unwrap();
        assert_eq!(view.state, PeerTrustState::PairedUnauth);
        assert!(view.scopes.is_empty());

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

        // Both observe AND control MUST be rejected before explicit authorization (pairing != authorization)
        assert_eq!(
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
            .unwrap_err()
            .0,
            ErrorCode::PeerNotAuthorized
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

        // Observe-only authorization allows observe but still blocks control
        let obs_auth = reg
            .authorize_peer(&ch.peer_id, vec!["observe".into()])
            .unwrap();
        assert_eq!(obs_auth.state, PeerTrustState::Authorized);
        let sig_obs = sign_peer_request(
            &rec.shared_key,
            ts,
            "n1-obs",
            "GET",
            "/api/v2/peer/remote/observe/dev-1",
            b"",
        );
        assert!(
            reg.verify_authenticated_request(
                &ch.peer_id,
                ts,
                "n1-obs",
                "GET",
                "/api/v2/peer/remote/observe/dev-1",
                b"",
                &sig_obs,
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

        // Revocation immediately drops control and broadcasts revocation event
        let mut rev_rx = reg.subscribe_revocations();
        reg.revoke_peer(&ch.peer_id).unwrap();
        assert_eq!(rev_rx.try_recv().unwrap(), ch.peer_id);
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
    fn x25519_mutual_key_agreement_derives_identical_shared_secret() {
        let reg_b = PeerRegistry::new();
        let ch = reg_b.init_pairing(
            Some("node-a".into()),
            "node-a-mac",
            "http://127.0.0.1:17320",
            Platform::Macos,
        );
        assert!(ch.verify_signature().is_ok());

        // Node A generates its ephemeral X25519 keypair and computes shared key locally
        let (a_secret, a_pub_hex) = generate_x25519_keypair();
        let a_derived = derive_x25519_shared_key(
            &a_secret,
            &ch.ephemeral_x25519_pubkey_hex,
            ch.pairing_id,
            &ch.pairing_code,
        )
        .unwrap();

        // Node B confirms using Node A's public key and 6-digit pairing code
        let view = reg_b
            .confirm_pairing_with_options(
                ch.pairing_id,
                &ch.pairing_code,
                PairConfirmOptions {
                    remote_x25519_pubkey_hex: Some(a_pub_hex),
                    remote_identity_pubkey_hex: Some(PeerRegistry::new().identity_pubkey_hex()),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(view.state, PeerTrustState::PairedUnauth);

        let b_rec = reg_b.get_record("node-a").unwrap();
        assert_eq!(b_rec.shared_key, a_derived);
    }

    #[test]
    fn signed_lan_beacon_verifies_and_rejects_tampering() {
        let reg_a = PeerRegistry::new();
        let reg_b = PeerRegistry::new();

        let mut beacon = reg_a.sign_beacon(
            "node-alpha",
            "Alpha Mac",
            Platform::Macos,
            "http://192.168.1.10:17321",
        );
        assert!(
            reg_b
                .record_discovered_beacon("node-beta", beacon.clone(), Some("192.168.1.10".into()))
                .unwrap()
        );
        // Self-beacon is ignored
        assert!(
            !reg_a
                .record_discovered_beacon("node-alpha", beacon.clone(), None)
                .unwrap()
        );

        let found = reg_b.list_discovered(DEFAULT_DISCOVERY_STALE_TTL_MS);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].node_id, "node-alpha");
        assert_eq!(found[0].peer_addr, "http://192.168.1.10:17321");

        // Tampering with peer_addr breaks Ed25519 signature verification
        beacon.peer_addr = "http://evil.invalid:17321".into();
        assert!(
            reg_b
                .record_discovered_beacon("node-beta", beacon, None)
                .is_err()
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
