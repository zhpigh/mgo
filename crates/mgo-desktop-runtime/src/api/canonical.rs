//! Desktop canonical request hashing.
//!
//! The frozen phone canonicalizer builds a value that requires a `device_id`.
//! Desktop targets deliberately have `device_id: None`, so the desktop
//! direction needs its own canonical value. It is versioned and reuses the
//! frozen canonical JSON writer; it does not alter the phone canonicalizer.

use mgo_core::phase1::{
    action::ActionPayload,
    domain::AuthorityScope,
    idempotency::CanonicalRequestHash,
    identity::{ActorId, IdempotencyKey},
};
use mgo_protocol::phase1::canonical::canonical_json_bytes;
use serde_json::{Value, json};
use sha2::{Digest, Sha256 as Sha256Hasher};

use super::DesktopApiError;

/// Stable name of the desktop canonicalization rule.
pub const DESKTOP_CANONICALIZATION: &str = "mgo-desktop-action-canonical-json-v1";

/// Canonical value for one desktop action.
pub fn desktop_canonical_value(
    scope: &AuthorityScope,
    actor_id: &ActorId,
    action: &ActionPayload,
    idempotency_key: &IdempotencyKey,
) -> Value {
    json!({
        "schema": "mgo.desktop.action.v1",
        "canonicalization": DESKTOP_CANONICALIZATION,
        "target_lineage_id": scope.target_lineage_id.as_str(),
        "target_id": scope.target_id.as_str(),
        "target_kind": scope.target_kind,
        "deployment_mode": scope.deployment_mode,
        "control_direction": scope.control_direction,
        "device_id": scope.device_id,
        "app_id": scope.app_id,
        "actor_id": actor_id.as_str(),
        "action": action,
        "idempotency_key": idempotency_key.as_str(),
    })
}

fn hash_value(value: &Value) -> Result<CanonicalRequestHash, DesktopApiError> {
    let bytes = canonical_json_bytes(value).map_err(|_| DesktopApiError::InvalidRequest)?;
    let digest = Sha256Hasher::digest(&bytes);
    let bytes: [u8; 32] = digest.into();
    Ok(CanonicalRequestHash::from_bytes(bytes))
}

/// Hash of the full canonical request (scope + actor + action + key).
pub fn desktop_canonical_hash(
    scope: &AuthorityScope,
    actor_id: &ActorId,
    action: &ActionPayload,
    idempotency_key: &IdempotencyKey,
) -> Result<CanonicalRequestHash, DesktopApiError> {
    hash_value(&desktop_canonical_value(
        scope,
        actor_id,
        action,
        idempotency_key,
    ))
}

/// Hash of the action payload alone.
pub fn desktop_payload_hash(
    action: &ActionPayload,
) -> Result<CanonicalRequestHash, DesktopApiError> {
    let value = serde_json::to_value(action).map_err(|_| DesktopApiError::InvalidRequest)?;
    hash_value(&value)
}
