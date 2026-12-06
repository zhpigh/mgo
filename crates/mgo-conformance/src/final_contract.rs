//! Mock-only models for the remediated WP1 target-scoped contracts. These types
//! contain no transport, process, native, device, credential, network, or
//! external-service behavior.

use crate::model::{DeploymentMode, Direction, ErrorCode, TargetKind};
use serde::{
    de::{self, MapAccess, SeqAccess, Visitor},
    Deserialize, Deserializer, Serialize,
};
use std::collections::BTreeSet;
use std::fmt;

/// Public WP1 bounds. The conformance crate mirrors these values without
/// importing or building the implementation crate.
pub const MAX_REQUEST_BYTES: usize = 1_048_576;
pub const MAX_TEXT_BYTES: usize = 16_384;
pub const MAX_PROOF_BYTES: usize = 65_536;
pub const MAX_EVIDENCE_BYTES: usize = 16_384;
pub const MAX_COLLECTION_ITEMS: usize = 1_024;
pub const MAX_TRANSFER_RECORDS: usize = 4_096;
pub const MAX_CAPABILITY_RECORDS: usize = 256;
pub const MAX_OBSERVATION_NODES: usize = 4_096;

/// A proof value that cannot be printed by accident. The bytes are an in-memory
/// mock fixture, not a real credential, and are exposed only through the
/// authenticated-peer method.
#[derive(Clone, PartialEq, Eq)]
pub struct SecretProof {
    bytes: Vec<u8>,
}

impl SecretProof {
    pub fn new_mock(bytes: impl Into<Vec<u8>>) -> Self {
        Self {
            bytes: bytes.into(),
        }
    }

    pub fn expose_to_authenticated_peer(
        &self,
        peer: &AuthenticatedPeer,
    ) -> Result<&[u8], ErrorCode> {
        if !peer.runtime_attested || peer.remote_principal_id.is_empty() {
            return Err(ErrorCode::PermissionDenied);
        }
        Ok(&self.bytes)
    }
}

impl fmt::Debug for SecretProof {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("SecretProof([redacted])")
    }
}

/// Mock evidence produced by a runtime attestation boundary. Caller-supplied
/// strings are not sufficient to construct an authenticated peer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthenticatedPeer {
    pub runtime_attested: bool,
    pub remote_principal_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiscoveryRequest {
    pub actor_id: String,
    pub include_unavailable: bool,
    pub limit: u32,
}

impl DiscoveryRequest {
    pub fn validate(&self) -> Result<(), ErrorCode> {
        if self.actor_id.is_empty()
            || self.actor_id.len() > MAX_TEXT_BYTES
            || self.limit == 0
            || self.limit as usize > MAX_COLLECTION_ITEMS
        {
            return Err(ErrorCode::InvalidRequest);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuditSummaryRequest {
    pub actor_id: String,
    pub operation_id: Option<String>,
    pub limit: u32,
}

impl AuditSummaryRequest {
    pub fn validate(&self) -> Result<(), ErrorCode> {
        if self.actor_id.is_empty()
            || self.actor_id.len() > MAX_TEXT_BYTES
            || self.limit == 0
            || self.limit as usize > MAX_COLLECTION_ITEMS
            || self
                .operation_id
                .as_ref()
                .is_some_and(|operation_id| operation_id.len() > MAX_TEXT_BYTES)
        {
            return Err(ErrorCode::InvalidRequest);
        }
        Ok(())
    }
}

/// Target-scoped authority identity. Device identity is present only for a
/// connected-phone target; all other directions use target/app/surface identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MockAuthorityScope {
    pub target_lineage_id: String,
    pub target_id: String,
    pub target_kind: TargetKind,
    pub deployment_mode: DeploymentMode,
    pub control_direction: Direction,
    pub device_id: Option<String>,
    pub app_id: Option<String>,
    pub surface_id: Option<String>,
    pub origin_peer_id: Option<String>,
    pub pairing_id: Option<String>,
    pub remote_principal_id: Option<String>,
    pub remote_session_generation: Option<u64>,
}

impl MockAuthorityScope {
    pub fn validate(&self) -> Result<(), ErrorCode> {
        if self.target_lineage_id.is_empty()
            || self.target_id.is_empty()
            || self.deployment_mode != self.control_direction.default_mode()
        {
            return Err(ErrorCode::InvalidRequest);
        }
        let expected_kind = match self.control_direction {
            Direction::LocalDesktop | Direction::ConnectedComputer => TargetKind::DesktopApp,
            Direction::ConnectedPhone => TargetKind::ConnectedPhone,
            Direction::LocalPhone => TargetKind::PhoneAppSurface,
        };
        if self.target_kind != expected_kind {
            return Err(ErrorCode::InvalidRequest);
        }
        let remote_identity = [
            self.origin_peer_id.as_deref(),
            self.pairing_id.as_deref(),
            self.remote_principal_id.as_deref(),
        ];
        let any_remote_identity = remote_identity.iter().any(Option::is_some);
        let all_remote_identity = remote_identity.iter().all(Option::is_some);
        if any_remote_identity != all_remote_identity
            || (self.remote_session_generation.is_some() && !all_remote_identity)
            || remote_identity
                .iter()
                .flatten()
                .any(|identity| identity.is_empty())
        {
            return Err(ErrorCode::InvalidRequest);
        }
        match self.control_direction {
            Direction::ConnectedPhone => {
                if self.device_id.as_deref().is_none_or(str::is_empty)
                    || self.app_id.is_some()
                    || self.surface_id.is_some()
                {
                    return Err(ErrorCode::InvalidRequest);
                }
            }
            Direction::LocalDesktop | Direction::ConnectedComputer => {
                if self.device_id.is_some()
                    || self.surface_id.is_some()
                    || self.app_id.as_deref().is_none_or(str::is_empty)
                {
                    return Err(ErrorCode::InvalidRequest);
                }
            }
            Direction::LocalPhone => {
                if self.device_id.is_some()
                    || self.app_id.as_deref().is_none_or(str::is_empty)
                    || self.surface_id.as_deref().is_none_or(str::is_empty)
                {
                    return Err(ErrorCode::InvalidRequest);
                }
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TargetDescriptor {
    pub target_id: String,
    pub authority_scope: MockAuthorityScope,
    pub display_name: Option<String>,
    pub available: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiscoveryReply {
    pub observed_at: u64,
    pub targets: Vec<TargetDescriptor>,
}

impl DiscoveryReply {
    pub fn validate(&self) -> Result<(), ErrorCode> {
        if self.targets.len() > MAX_COLLECTION_ITEMS {
            return Err(ErrorCode::InvalidRequest);
        }
        let mut target_ids = BTreeSet::new();
        for target in &self.targets {
            target.authority_scope.validate()?;
            if target.target_id.is_empty()
                || target.authority_scope.target_id != target.target_id
                || target
                    .display_name
                    .as_ref()
                    .is_some_and(|name| name.len() > MAX_TEXT_BYTES)
                || !target_ids.insert(target.target_id.as_str())
            {
                return Err(ErrorCode::InvalidRequest);
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuditRecord {
    pub record_id: String,
    pub actor_id: String,
    pub authority_scope: MockAuthorityScope,
    pub occurred_at: u64,
}

impl AuditRecord {
    pub fn validate(&self) -> Result<(), ErrorCode> {
        if self.record_id.is_empty()
            || self.actor_id.is_empty()
            || self.record_id.len() > MAX_TEXT_BYTES
            || self.actor_id.len() > MAX_TEXT_BYTES
        {
            return Err(ErrorCode::InvalidRequest);
        }
        self.authority_scope.validate()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuditSummaryRecord {
    pub record: AuditRecord,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuditHealth {
    pub available: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuditSummaryReply {
    pub records: Vec<AuditSummaryRecord>,
    pub health: AuditHealth,
    pub truncated: bool,
}

impl AuditSummaryReply {
    pub fn validate(&self) -> Result<(), ErrorCode> {
        if self.records.len() > MAX_COLLECTION_ITEMS {
            return Err(ErrorCode::InvalidRequest);
        }
        for record in &self.records {
            record.record.validate()?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "op",
    content = "params",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum TypedClientRequest {
    DiscoverTargets { request: DiscoveryRequest },
    GetAuditSummary { request: AuditSummaryRequest },
}

impl TypedClientRequest {
    pub fn validate(&self) -> Result<(), ErrorCode> {
        match self {
            Self::DiscoverTargets { request } => request.validate(),
            Self::GetAuditSummary { request } => request.validate(),
        }
    }

    pub const fn response_operation(&self) -> &'static str {
        match self {
            Self::DiscoverTargets { .. } => "targets",
            Self::GetAuditSummary { .. } => "audit_summary",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeRemotePrincipalEvidence {
    pub pairing_id: String,
    pub target_id: String,
    pub target_session_id: String,
    pub session_generation: u64,
    pub remote_principal_id: String,
    pub attested_by: String,
    pub attested: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemotePrincipalRequest {
    pub pairing_id: String,
    pub authority_scope: MockAuthorityScope,
    pub target_session_id: String,
    pub session_generation: u64,
    pub caller_asserted_actor_id: String,
    pub runtime_evidence: Option<RuntimeRemotePrincipalEvidence>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemotePrincipalMapping {
    pub pairing_id: String,
    pub target_id: String,
    pub target_session_id: String,
    pub session_generation: u64,
    pub remote_principal_id: String,
    pub audit_actor_id: String,
}

pub trait PeerAuthorityHook {
    fn map_remote_principal(
        &self,
        request: RemotePrincipalRequest,
    ) -> Result<RemotePrincipalMapping, ErrorCode>;
}

/// Mock implementation of the runtime-attested WP4b seam. The caller assertion
/// is retained only for audit; it can never become the authoritative principal.
#[derive(Debug, Clone, Copy, Default)]
pub struct RuntimeAttestedPeerAuthorityHook;

impl PeerAuthorityHook for RuntimeAttestedPeerAuthorityHook {
    fn map_remote_principal(
        &self,
        request: RemotePrincipalRequest,
    ) -> Result<RemotePrincipalMapping, ErrorCode> {
        request.authority_scope.validate()?;
        if request.pairing_id.is_empty()
            || request.target_session_id.is_empty()
            || request.session_generation == 0
            || request.authority_scope.pairing_id.as_deref() != Some(request.pairing_id.as_str())
            || request.authority_scope.remote_session_generation != Some(request.session_generation)
        {
            return Err(ErrorCode::PermissionDenied);
        }
        let evidence = request
            .runtime_evidence
            .ok_or(ErrorCode::PermissionDenied)?;
        if !evidence.attested
            || evidence.attested_by != "wp4b-runtime"
            || evidence.remote_principal_id.is_empty()
            || evidence.pairing_id != request.pairing_id
            || evidence.target_id != request.authority_scope.target_id
            || evidence.target_session_id != request.target_session_id
            || evidence.session_generation != request.session_generation
            || request.authority_scope.remote_principal_id.as_deref()
                != Some(evidence.remote_principal_id.as_str())
        {
            return Err(ErrorCode::PermissionDenied);
        }
        Ok(RemotePrincipalMapping {
            pairing_id: request.pairing_id,
            target_id: request.authority_scope.target_id,
            target_session_id: request.target_session_id,
            session_generation: request.session_generation,
            remote_principal_id: evidence.remote_principal_id,
            audit_actor_id: request.caller_asserted_actor_id,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PairingActorClass {
    HumanConfirmed,
    AiOrUntrusted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PairingHarnessOperation {
    DiscoverTargets,
    GetAuditSummary,
}

/// Pairing-aware mock Harness admission. A targetless human operation is valid,
/// while AI/untrusted callers and mismatched outer/inner target scopes fail
/// closed before any typed operation runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PairingHarnessRequest {
    pub actor_id: String,
    pub actor_class: PairingActorClass,
    pub human_confirmed: bool,
    pub operation: PairingHarnessOperation,
    pub outer_target_id: Option<String>,
    pub inner_authority_scope: Option<MockAuthorityScope>,
}

impl PairingHarnessRequest {
    pub fn validate(&self) -> Result<(), ErrorCode> {
        if self.actor_id.is_empty() || self.actor_id.len() > MAX_TEXT_BYTES {
            return Err(ErrorCode::InvalidRequest);
        }
        if self.actor_class == PairingActorClass::AiOrUntrusted || !self.human_confirmed {
            return Err(ErrorCode::PermissionDenied);
        }
        if let Some(scope) = &self.inner_authority_scope {
            scope.validate()?;
            if self
                .outer_target_id
                .as_ref()
                .is_some_and(|target_id| target_id != &scope.target_id)
            {
                return Err(ErrorCode::PermissionDenied);
            }
        }
        Ok(())
    }

    pub const fn response_operation(&self) -> &'static str {
        match self.operation {
            PairingHarnessOperation::DiscoverTargets => "targets",
            PairingHarnessOperation::GetAuditSummary => "audit_summary",
        }
    }
}

struct StrictValue;

impl<'de> Deserialize<'de> for StrictValue {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer
            .deserialize_any(StrictValue)
            .map(|()| StrictValue)
    }
}

impl<'de> Visitor<'de> for StrictValue {
    type Value = ();

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("valid JSON without duplicate object fields")
    }

    fn visit_bool<E: de::Error>(self, _value: bool) -> Result<(), E> {
        Ok(())
    }

    fn visit_i64<E: de::Error>(self, _value: i64) -> Result<(), E> {
        Ok(())
    }

    fn visit_u64<E: de::Error>(self, _value: u64) -> Result<(), E> {
        Ok(())
    }

    fn visit_f64<E: de::Error>(self, _value: f64) -> Result<(), E> {
        Ok(())
    }

    fn visit_str<E: de::Error>(self, _value: &str) -> Result<(), E> {
        Ok(())
    }

    fn visit_none<E: de::Error>(self) -> Result<(), E> {
        Ok(())
    }

    fn visit_unit<E: de::Error>(self) -> Result<(), E> {
        Ok(())
    }

    fn visit_some<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_any(StrictValue)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut sequence: A) -> Result<(), A::Error> {
        while sequence.next_element::<StrictValue>()?.is_some() {}
        Ok(())
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        let mut keys = BTreeSet::new();
        while let Some(key) = map.next_key::<String>()? {
            if !keys.insert(key) {
                return Err(de::Error::custom("duplicate object field"));
            }
            map.next_value::<StrictValue>()?;
        }
        Ok(())
    }
}

/// Serde's `deny_unknown_fields` does not reject duplicate known keys. This
/// mock parser guard performs the required raw-JSON duplicate-field check
/// before deserializing the typed boundary.
pub fn parse_rejecting_duplicate_fields<T: de::DeserializeOwned>(
    raw: &str,
) -> Result<T, ErrorCode> {
    let _: StrictValue = serde_json::from_str(raw).map_err(|_| ErrorCode::InvalidRequest)?;
    serde_json::from_str(raw).map_err(|_| ErrorCode::InvalidRequest)
}
