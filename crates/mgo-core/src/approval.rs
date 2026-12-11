use crate::domain::{Action, ErrorCode, hex_decode, hex_encode, now_ms, sha256_hex};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fmt;
use std::sync::Mutex;
use subtle::ConstantTimeEq;
use uuid::Uuid;

type HmacSha256 = Hmac<Sha256>;

/// Default short lifetime for a daemon-issued human approval token (60 seconds).
pub const DEFAULT_APPROVAL_TTL_MS: u64 = 60_000;
/// Maximum permitted TTL when issuing an approval token (5 minutes).
pub const MAX_APPROVAL_TTL_MS: u64 = 300_000;
/// Lifetime of redacted pending-approval prompts surfaced to Mirror UI.
pub const PENDING_APPROVAL_TTL_MS: u64 = 60_000;
const MAX_PENDING_APPROVALS: usize = 64;

/// Daemon-issued, HMAC-SHA256 signed, single-use human approval token bound to
/// `(device_id, app_id, action_kind, payload_digest, nonce, expires_at_ms)`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalToken {
    #[serde(default)]
    pub device_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_id: Option<String>,
    #[serde(default)]
    pub action_kind: String,
    #[serde(default)]
    pub payload_digest: String,
    #[serde(default)]
    pub nonce: String,
    #[serde(default)]
    pub approver: String,
    #[serde(default)]
    pub issued_at_ms: u64,
    #[serde(default)]
    pub expires_at_ms: u64,
    /// Hex-encoded HMAC-SHA256 signature computed with the daemon's ephemeral secret key.
    #[serde(default)]
    pub signature: String,
}

impl fmt::Debug for ApprovalToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ApprovalToken")
            .field("device_id", &self.device_id)
            .field("app_id", &self.app_id)
            .field("action_kind", &self.action_kind)
            .field("payload_digest", &self.payload_digest)
            .field("nonce", &"[REDACTED]")
            .field("approver", &self.approver)
            .field("issued_at_ms", &self.issued_at_ms)
            .field("expires_at_ms", &self.expires_at_ms)
            .field("signature", &"[REDACTED]")
            .finish()
    }
}

/// Redacted structured metadata returned when a daemon requires human approval
/// for a high-risk action (local or cross-peer).
/// Never stores raw free-text payloads, token signatures, or nonces.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalRequiredInfo {
    pub approval_id: Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_node_id: Option<String>,
    pub target_device_id: String,
    pub action_kind: String,
    pub payload_digest: String,
    pub expires_at_ms: u64,
}

/// Redacted pending high-risk approval prompt surfaced to the human operator / Mirror UI.
/// Never stores raw free-text action payloads — only `action_kind` and `payload_digest`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingApproval {
    pub pending_id: Uuid,
    pub session_id: Uuid,
    pub device_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_id: Option<String>,
    pub action_kind: String,
    pub payload_digest: String,
    pub created_at_ms: u64,
    pub expires_at_ms: u64,
}

pub struct HighRiskPolicy {
    pub sensitive_app_patterns: Vec<String>,
    pub sensitive_payload_patterns: Vec<String>,
    secret_key: [u8; 32],
    spent_nonces: Mutex<HashMap<String, u64>>,
    pending_approvals: Mutex<HashMap<Uuid, PendingApproval>>,
}

impl fmt::Debug for HighRiskPolicy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HighRiskPolicy")
            .field("sensitive_app_patterns", &self.sensitive_app_patterns)
            .field(
                "sensitive_payload_patterns",
                &self.sensitive_payload_patterns,
            )
            .field("secret_key", &"[REDACTED]")
            .finish()
    }
}

impl Default for HighRiskPolicy {
    fn default() -> Self {
        Self::new()
    }
}

/// Content-bound SHA-256 digest over `(app_id, action_kind, payload)`.
/// Note: this plain digest is NOT sufficient to authorize a high-risk action on its own;
/// execution requires a daemon-signed [`ApprovalToken`] issued via `human/approve`.
pub fn compute_approval_digest(app_id: Option<&str>, action: &Action) -> String {
    let canonical = format!(
        "v2|app={}|kind={}|payload={}",
        app_id.unwrap_or(""),
        action.kind_name(),
        action.canonical_payload()
    );
    sha256_hex(canonical.as_bytes())
}

fn generate_ephemeral_secret_key() -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"mgo-approval-ephemeral-key-v2\0");
    // 3 * 122 = 366 bits of OS CSPRNG entropy via uuid v4 (getrandom).
    hasher.update(Uuid::new_v4().as_bytes());
    hasher.update(Uuid::new_v4().as_bytes());
    hasher.update(Uuid::new_v4().as_bytes());
    let digest = hasher.finalize();
    let mut key = [0u8; 32];
    key.copy_from_slice(&digest);
    key
}

fn generate_nonce() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

fn update_len_prefixed(mac: &mut HmacSha256, bytes: &[u8]) {
    mac.update(&(bytes.len() as u32).to_be_bytes());
    mac.update(bytes);
}

#[allow(clippy::too_many_arguments)]
fn sign_approval_fields(
    secret_key: &[u8; 32],
    device_id: &str,
    app_id: Option<&str>,
    action_kind: &str,
    payload_digest: &str,
    nonce: &str,
    approver: &str,
    issued_at_ms: u64,
    expires_at_ms: u64,
) -> String {
    let mut mac = <HmacSha256 as Mac>::new_from_slice(secret_key).expect("hmac key size");
    mac.update(b"mgo-approval-v2\0");
    update_len_prefixed(&mut mac, device_id.as_bytes());
    match app_id {
        Some(app) => {
            mac.update(&[1u8]);
            update_len_prefixed(&mut mac, app.as_bytes());
        }
        None => {
            mac.update(&[0u8]);
        }
    }
    update_len_prefixed(&mut mac, action_kind.as_bytes());
    update_len_prefixed(&mut mac, payload_digest.as_bytes());
    update_len_prefixed(&mut mac, nonce.as_bytes());
    update_len_prefixed(&mut mac, approver.as_bytes());
    mac.update(&issued_at_ms.to_be_bytes());
    mac.update(&expires_at_ms.to_be_bytes());
    hex_encode(&mac.finalize().into_bytes())
}

fn is_valid_action_kind(kind: &str) -> bool {
    matches!(
        kind,
        "tap" | "swipe" | "key" | "text" | "launch_app" | "home" | "back"
    )
}

fn is_valid_sha256_hex(digest: &str) -> bool {
    digest.len() == 64 && hex_decode(digest).map(|b| b.len() == 32).unwrap_or(false)
}

impl HighRiskPolicy {
    pub fn new() -> Self {
        Self::with_secret(generate_ephemeral_secret_key())
    }

    pub fn with_secret(secret_key: [u8; 32]) -> Self {
        Self {
            sensitive_app_patterns: vec![
                "settings".to_string(),
                "wallet".to_string(),
                "pay".to_string(),
                "bank".to_string(),
                "keychain".to_string(),
                "admin".to_string(),
            ],
            sensitive_payload_patterns: vec![
                "transfer".to_string(),
                "confirm_payment".to_string(),
                "delete_account".to_string(),
                "factory_reset".to_string(),
                "sudo ".to_string(),
                "rm -rf".to_string(),
            ],
            secret_key,
            spent_nonces: Mutex::new(HashMap::new()),
            pending_approvals: Mutex::new(HashMap::new()),
        }
    }

    pub fn is_high_risk(&self, app_id: Option<&str>, action: &Action) -> bool {
        if let Some(app) = app_id {
            let lower = app.to_ascii_lowercase();
            if self
                .sensitive_app_patterns
                .iter()
                .any(|p| lower.contains(&p.to_ascii_lowercase()))
            {
                return true;
            }
        }
        if let Action::LaunchApp { app_id: target } = action {
            let lower = target.to_ascii_lowercase();
            if self
                .sensitive_app_patterns
                .iter()
                .any(|p| lower.contains(&p.to_ascii_lowercase()))
            {
                return true;
            }
        }
        let payload_lower = action.canonical_payload().to_ascii_lowercase();
        self.sensitive_payload_patterns
            .iter()
            .any(|p| payload_lower.contains(&p.to_ascii_lowercase()))
    }

    /// Issues a single-use, short-TTL, HMAC-SHA256 signed approval token bound to
    /// `(device_id, app_id, action.kind_name(), action.payload_sha256(), nonce, expires_at_ms)`.
    pub fn issue_token(
        &self,
        device_id: &str,
        app_id: Option<&str>,
        action: &Action,
        approver: &str,
        ttl_ms: Option<u64>,
    ) -> ApprovalToken {
        let ttl = ttl_ms
            .unwrap_or(DEFAULT_APPROVAL_TTL_MS)
            .clamp(1, MAX_APPROVAL_TTL_MS);
        self.issue_token_at(
            device_id,
            app_id,
            action.kind_name(),
            &action.payload_sha256(),
            approver,
            now_ms(),
            ttl,
        )
    }

    /// Issues a signed approval token from already-redacted `(action_kind, payload_digest)` metadata.
    pub fn issue_token_for_digest(
        &self,
        device_id: &str,
        app_id: Option<&str>,
        action_kind: &str,
        payload_digest: &str,
        approver: &str,
        ttl_ms: Option<u64>,
    ) -> Result<ApprovalToken, (ErrorCode, String)> {
        if !is_valid_action_kind(action_kind) {
            return Err((
                ErrorCode::InvalidInput,
                "invalid action_kind for approval token".to_string(),
            ));
        }
        let normalized_digest = payload_digest.to_ascii_lowercase();
        if !is_valid_sha256_hex(&normalized_digest) {
            return Err((
                ErrorCode::InvalidInput,
                "payload_digest must be a 64-char hex SHA-256 digest".to_string(),
            ));
        }
        let ttl = ttl_ms
            .unwrap_or(DEFAULT_APPROVAL_TTL_MS)
            .clamp(1, MAX_APPROVAL_TTL_MS);
        Ok(self.issue_token_at(
            device_id,
            app_id,
            action_kind,
            &normalized_digest,
            approver,
            now_ms(),
            ttl,
        ))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn issue_token_at(
        &self,
        device_id: &str,
        app_id: Option<&str>,
        action_kind: &str,
        payload_digest: &str,
        approver: &str,
        issued_at_ms: u64,
        ttl_ms: u64,
    ) -> ApprovalToken {
        let nonce = generate_nonce();
        let expires_at_ms = issued_at_ms.saturating_add(ttl_ms);
        let approver_clean = if approver.trim().is_empty() {
            "human"
        } else {
            approver.trim()
        };
        let signature = sign_approval_fields(
            &self.secret_key,
            device_id,
            app_id,
            action_kind,
            payload_digest,
            &nonce,
            approver_clean,
            issued_at_ms,
            expires_at_ms,
        );
        ApprovalToken {
            device_id: device_id.to_string(),
            app_id: app_id.map(ToString::to_string),
            action_kind: action_kind.to_string(),
            payload_digest: payload_digest.to_string(),
            nonce,
            approver: approver_clean.to_string(),
            issued_at_ms,
            expires_at_ms,
            signature,
        }
    }

    /// Evaluates whether a high-risk action may execute using a single-use daemon-signed token.
    /// Fails closed with `ErrorCode::ApprovalRequired` on missing, forged, mismatched, expired,
    /// wrong-device, or replayed tokens. Never leaks the secret key or mints a valid signature.
    pub fn evaluate(
        &self,
        device_id: &str,
        app_id: Option<&str>,
        action: &Action,
        token: Option<&ApprovalToken>,
    ) -> Result<(), (ErrorCode, String)> {
        self.evaluate_at(device_id, app_id, action, token, now_ms())
    }

    pub fn evaluate_at(
        &self,
        device_id: &str,
        app_id: Option<&str>,
        action: &Action,
        token: Option<&ApprovalToken>,
        now: u64,
    ) -> Result<(), (ErrorCode, String)> {
        if !self.is_high_risk(app_id, action) {
            return Ok(());
        }
        let expected_payload_digest = action.payload_sha256();
        let Some(tok) = token else {
            return Err((
                ErrorCode::ApprovalRequired,
                format!(
                    "high-risk action requires daemon-signed human approval (action_kind={}, payload_digest={})",
                    action.kind_name(),
                    expected_payload_digest
                ),
            ));
        };

        if tok.nonce.is_empty() || tok.signature.is_empty() {
            return Err((
                ErrorCode::ApprovalRequired,
                "approval token is missing required signature or nonce".to_string(),
            ));
        }

        if tok.device_id != device_id {
            return Err((
                ErrorCode::ApprovalRequired,
                "approval token device_id does not match target device".to_string(),
            ));
        }

        if tok.app_id.as_deref() != app_id {
            return Err((
                ErrorCode::ApprovalRequired,
                "approval token app_id does not match request".to_string(),
            ));
        }

        if tok.action_kind != action.kind_name() {
            return Err((
                ErrorCode::ApprovalRequired,
                "approval token action_kind does not match request".to_string(),
            ));
        }

        let digest_ok = tok.payload_digest.len() == expected_payload_digest.len()
            && bool::from(
                tok.payload_digest
                    .as_bytes()
                    .ct_eq(expected_payload_digest.as_bytes()),
            );
        if !digest_ok {
            return Err((
                ErrorCode::ApprovalRequired,
                "approval token payload_digest does not match request".to_string(),
            ));
        }

        let expected_sig = sign_approval_fields(
            &self.secret_key,
            &tok.device_id,
            tok.app_id.as_deref(),
            &tok.action_kind,
            &tok.payload_digest,
            &tok.nonce,
            &tok.approver,
            tok.issued_at_ms,
            tok.expires_at_ms,
        );
        let sig_ok = tok.signature.len() == expected_sig.len()
            && bool::from(tok.signature.as_bytes().ct_eq(expected_sig.as_bytes()));
        if !sig_ok {
            return Err((
                ErrorCode::ApprovalRequired,
                "approval token signature invalid".to_string(),
            ));
        }

        if tok.expires_at_ms == 0
            || tok.issued_at_ms > tok.expires_at_ms
            || now >= tok.expires_at_ms
        {
            return Err((
                ErrorCode::ApprovalRequired,
                "approval token expired".to_string(),
            ));
        }

        let mut spent = self.spent_nonces.lock().expect("approval nonce lock");
        spent.retain(|_, exp_ms| *exp_ms > now);
        if spent.contains_key(&tok.nonce) {
            return Err((
                ErrorCode::ApprovalRequired,
                "approval token already consumed (single-use)".to_string(),
            ));
        }
        spent.insert(tok.nonce.clone(), tok.expires_at_ms);
        Ok(())
    }

    /// Records a redacted pending approval prompt for Mirror UI / human confirmation.
    pub fn record_pending(
        &self,
        session_id: Uuid,
        device_id: &str,
        app_id: Option<&str>,
        action: &Action,
    ) -> PendingApproval {
        let now = now_ms();
        let action_kind = action.kind_name().to_string();
        let payload_digest = action.payload_sha256();
        let mut map = self
            .pending_approvals
            .lock()
            .expect("pending approvals lock");
        map.retain(|_, p| p.expires_at_ms > now);
        if let Some(existing) = map.values_mut().find(|p| {
            p.session_id == session_id
                && p.device_id == device_id
                && p.app_id.as_deref() == app_id
                && p.action_kind == action_kind
                && p.payload_digest == payload_digest
        }) {
            existing.expires_at_ms = now.saturating_add(PENDING_APPROVAL_TTL_MS);
            return existing.clone();
        }
        if map.len() >= MAX_PENDING_APPROVALS
            && let Some(oldest_id) = map
                .values()
                .min_by_key(|p| p.created_at_ms)
                .map(|p| p.pending_id)
        {
            map.remove(&oldest_id);
        }
        let item = PendingApproval {
            pending_id: Uuid::new_v4(),
            session_id,
            device_id: device_id.to_string(),
            app_id: app_id.map(ToString::to_string),
            action_kind,
            payload_digest,
            created_at_ms: now,
            expires_at_ms: now.saturating_add(PENDING_APPROVAL_TTL_MS),
        };
        map.insert(item.pending_id, item.clone());
        item
    }

    pub fn list_pending(&self, session_id: Option<Uuid>) -> Vec<PendingApproval> {
        let now = now_ms();
        let mut map = self
            .pending_approvals
            .lock()
            .expect("pending approvals lock");
        map.retain(|_, p| p.expires_at_ms > now);
        let mut items: Vec<PendingApproval> = map
            .values()
            .filter(|p| session_id.is_none_or(|sid| p.session_id == sid))
            .cloned()
            .collect();
        items.sort_by_key(|p| p.created_at_ms);
        items
    }

    pub fn take_pending(
        &self,
        pending_id: Uuid,
        expected_session_id: Uuid,
    ) -> Result<PendingApproval, (ErrorCode, String)> {
        let now = now_ms();
        let mut map = self
            .pending_approvals
            .lock()
            .expect("pending approvals lock");
        map.retain(|_, p| p.expires_at_ms > now);
        let Some(item) = map.get(&pending_id) else {
            return Err((
                ErrorCode::NotFound,
                "pending approval prompt not found or expired".to_string(),
            ));
        };
        if item.session_id != expected_session_id {
            return Err((
                ErrorCode::InvalidInput,
                "pending approval does not belong to this session".to_string(),
            ));
        }
        Ok(map.remove(&pending_id).expect("checked present"))
    }

    /// Atomically takes an active (non-expired) pending approval by its `pending_id`,
    /// covering both local sessions and remote-peer-originated target pending approvals.
    pub fn take_pending_by_id(
        &self,
        pending_id: Uuid,
    ) -> Result<PendingApproval, (ErrorCode, String)> {
        let now = now_ms();
        let mut map = self
            .pending_approvals
            .lock()
            .expect("pending approvals lock");
        map.retain(|_, p| p.expires_at_ms > now);
        map.remove(&pending_id).ok_or_else(|| {
            (
                ErrorCode::NotFound,
                "pending approval prompt not found or expired".to_string(),
            )
        })
    }

    pub fn dismiss_pending(&self, pending_id: Uuid) -> bool {
        let mut map = self
            .pending_approvals
            .lock()
            .expect("pending approvals lock");
        map.remove(&pending_id).is_some()
    }

    /// Returns the count of currently active (non-expired) pending high-risk approvals.
    pub fn pending_count(&self) -> usize {
        let now = now_ms();
        let map = self
            .pending_approvals
            .lock()
            .expect("pending approvals lock");
        map.values().filter(|p| p.expires_at_ms > now).count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn high_risk_rejects_missing_forged_plain_sha256_mismatched_wrong_device_and_accepts_once() {
        let secret = [0x42u8; 32];
        let policy = HighRiskPolicy::with_secret(secret);
        let device = "mock-android-01";
        let action = Action::Text {
            text: "confirm_payment 100".to_string(),
        };
        assert!(policy.is_high_risk(None, &action));

        // 1. Missing token rejected without leaking secret or raw text
        let (code, msg) = policy.evaluate(device, None, &action, None).unwrap_err();
        assert_eq!(code, ErrorCode::ApprovalRequired);
        assert!(!msg.contains("confirm_payment"));
        assert!(!msg.contains(&hex_encode(&secret)));

        // 2. Forged plain-SHA256 token rejected
        let plain_digest = compute_approval_digest(None, &action);
        let forged_plain = ApprovalToken {
            device_id: device.to_string(),
            app_id: None,
            action_kind: action.kind_name().to_string(),
            payload_digest: action.payload_sha256(),
            nonce: "forged-nonce-1".to_string(),
            approver: "ai-forger".to_string(),
            issued_at_ms: now_ms(),
            expires_at_ms: now_ms() + 60_000,
            signature: plain_digest.clone(),
        };
        let (code, msg) = policy
            .evaluate(device, None, &action, Some(&forged_plain))
            .unwrap_err();
        assert_eq!(code, ErrorCode::ApprovalRequired);
        assert!(!msg.contains(&hex_encode(&secret)));

        // 3. Token signed by a different daemon secret key rejected
        let other_daemon = HighRiskPolicy::with_secret([0x99u8; 32]);
        let wrong_key_tok = other_daemon.issue_token(device, None, &action, "owner", None);
        assert_eq!(
            policy
                .evaluate(device, None, &action, Some(&wrong_key_tok))
                .unwrap_err()
                .0,
            ErrorCode::ApprovalRequired
        );

        // 4. Mismatched content rejected
        let wrong_content_tok = policy.issue_token(
            device,
            None,
            &Action::Text {
                text: "confirm_payment 999".to_string(),
            },
            "owner",
            None,
        );
        assert_eq!(
            policy
                .evaluate(device, None, &action, Some(&wrong_content_tok))
                .unwrap_err()
                .0,
            ErrorCode::ApprovalRequired
        );

        // 5. Wrong device rejected
        let wrong_device_tok = policy.issue_token("mock-android-02", None, &action, "owner", None);
        assert_eq!(
            policy
                .evaluate(device, None, &action, Some(&wrong_device_tok))
                .unwrap_err()
                .0,
            ErrorCode::ApprovalRequired
        );

        // 6. Wrong app_id rejected
        let wrong_app_tok =
            policy.issue_token(device, Some("com.example.wallet"), &action, "owner", None);
        assert_eq!(
            policy
                .evaluate(device, None, &action, Some(&wrong_app_tok))
                .unwrap_err()
                .0,
            ErrorCode::ApprovalRequired
        );

        // 7. Valid daemon-issued token accepted ONCE
        let valid_tok = policy.issue_token(device, None, &action, "owner", None);
        assert!(
            policy
                .evaluate(device, None, &action, Some(&valid_tok))
                .is_ok()
        );

        // 8. Replay of the exact same token MUST be rejected
        let (replay_code, replay_msg) = policy
            .evaluate(device, None, &action, Some(&valid_tok))
            .unwrap_err();
        assert_eq!(replay_code, ErrorCode::ApprovalRequired);
        assert!(replay_msg.contains("single-use"));
    }

    #[test]
    fn expired_and_tampered_tokens_are_rejected() {
        let policy = HighRiskPolicy::with_secret([0x11u8; 32]);
        let device = "mock-android-01";
        let action = Action::LaunchApp {
            app_id: "com.example.wallet".to_string(),
        };

        // Issued at t=1000 with TTL=500 -> expires at t=1500
        let tok = policy.issue_token_at(
            device,
            Some("com.example.wallet"),
            action.kind_name(),
            &action.payload_sha256(),
            "owner",
            1_000,
            500,
        );

        // Tampering with expires_at_ms breaks HMAC signature
        let mut tampered = tok.clone();
        tampered.expires_at_ms = 9_999_999;
        assert_eq!(
            policy
                .evaluate_at(
                    device,
                    Some("com.example.wallet"),
                    &action,
                    Some(&tampered),
                    1_200
                )
                .unwrap_err()
                .0,
            ErrorCode::ApprovalRequired
        );

        // At t=1500 (at/past expiry) -> rejected as expired
        let (code, msg) = policy
            .evaluate_at(
                device,
                Some("com.example.wallet"),
                &action,
                Some(&tok),
                1_500,
            )
            .unwrap_err();
        assert_eq!(code, ErrorCode::ApprovalRequired);
        assert!(msg.contains("expired"));

        // At t=1499 (before expiry) -> accepted once
        assert!(
            policy
                .evaluate_at(
                    device,
                    Some("com.example.wallet"),
                    &action,
                    Some(&tok),
                    1_499
                )
                .is_ok()
        );
    }

    #[test]
    fn debug_format_redacts_secret_key() {
        let secret = [0xABu8; 32];
        let policy = HighRiskPolicy::with_secret(secret);
        let dbg = format!("{policy:?}");
        assert!(dbg.contains("[REDACTED]"));
        assert!(!dbg.contains("171, 171"));
        assert!(!dbg.contains(&hex_encode(&secret)));

        let tok = policy.issue_token(
            "mock-android-01",
            None,
            &Action::LaunchApp {
                app_id: "com.android.settings".into(),
            },
            "owner",
            None,
        );
        let tok_dbg = format!("{tok:?}");
        assert!(tok_dbg.contains("[REDACTED]"));
        assert!(!tok_dbg.contains(&tok.signature));
        assert!(!tok_dbg.contains(&tok.nonce));
    }

    #[test]
    fn take_pending_by_id_consumes_once_and_supports_remote_nil_session() {
        let policy = HighRiskPolicy::new();
        let action = Action::LaunchApp {
            app_id: "com.apple.settings".into(),
        };
        let p = policy.record_pending(Uuid::nil(), "mock-android-01", None, &action);
        assert_eq!(policy.pending_count(), 1);
        let taken = policy
            .take_pending_by_id(p.pending_id)
            .expect("must take active pending approval");
        assert_eq!(taken.pending_id, p.pending_id);
        assert_eq!(taken.device_id, "mock-android-01");
        assert_eq!(policy.pending_count(), 0);
        let (code, _) = policy
            .take_pending_by_id(p.pending_id)
            .expect_err("second take must fail NotFound");
        assert_eq!(code, ErrorCode::NotFound);
    }

    #[test]
    fn legacy_plain_digest_json_deserializes_and_fails_closed() {
        let policy = HighRiskPolicy::new();
        let action = Action::Text {
            text: "confirm_payment 50".to_string(),
        };
        let legacy_json = serde_json::json!({
            "digest": compute_approval_digest(None, &action),
            "approver": "ai",
            "issued_at_ms": now_ms(),
        });
        let tok: ApprovalToken = serde_json::from_value(legacy_json).unwrap();
        assert_eq!(
            policy
                .evaluate("mock-android-01", None, &action, Some(&tok))
                .unwrap_err()
                .0,
            ErrorCode::ApprovalRequired
        );
    }
}
