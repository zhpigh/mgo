use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256 as Sha256Digest};

use crate::phase1::{
    action::{ActionPayload, HeldInputKind, InputCleanupResult},
    bounds::{collection, request_bytes},
    capability::Sha256,
    delivery::{DeliveryDisposition, EffectConfirmation},
    domain::{AuthorityScope, ControlDirection, TargetKind},
    error::{ContractError, ErrorCode},
    idempotency::{CanonicalRequestHash, IdempotencyRecord, OriginalOperationScope},
    identity::{
        ActorId, BackendInstanceId, BootId, ClaimEpoch, ClaimId, FenceEpoch, GrantId,
        IdempotencyAliasId, IdempotencyKey, OperationLineageId, PairingId, PeerId,
        RemotePrincipalId, SessionGeneration, SessionId, TargetId, TargetLineageId, TimestampMs,
        TransferId,
    },
    version::SchemaVersion,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum TransferPhase {
    Requested,
    SourceSealed,
    Reconciled,
    Exported,
    Staged,
    CommitAuthorized,
    Active,
    Ready,
    Completed,
    Aborted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum TransferLedgerOwner {
    Source,
    Destination,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum TransferRecoveryAction {
    ResumeSourceSeal,
    ReconcileAndExport,
    ResumeCompleteExport,
    ResumeStagingSameManifest,
    RetryAuthorizedActivation,
    ResolveActivationCommit,
    RevalidateDestinationBeforeReady,
    DestinationAuthority,
    ResumeSourceOnlyWithProofNoActivation,
    FailClosedTransferIncomplete,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransferEndpoint {
    pub authority_scope: AuthorityScope,
    pub target_id: TargetId,
    pub epoch: u64,
    pub peer_id: PeerId,
}

impl TransferEndpoint {
    fn validate(&self, lineage: &TargetLineageId) -> Result<(), ContractError> {
        self.authority_scope.validate()?;
        if self.authority_scope.target_lineage_id != *lineage
            || self.authority_scope.target_id != self.target_id
            || self
                .authority_scope
                .origin_peer_id
                .as_ref()
                .is_some_and(|origin_peer_id| origin_peer_id != &self.peer_id)
            || self.epoch == 0
        {
            return Err(ContractError::InvalidScope);
        }
        Ok(())
    }
}

/// Authenticated retained-key alias. The original durable tuple is immutable;
/// the destination's scoped tuple maps to the same operation lineage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IdempotencyAlias {
    pub alias_id: IdempotencyAliasId,
    pub original_authority_scope: AuthorityScope,
    pub original_target_id: TargetId,
    pub actor_id: ActorId,
    pub idempotency_key: IdempotencyKey,
    /// Immutable hash of the complete original target-scoped request.
    pub canonical_hash: CanonicalRequestHash,
    /// Immutable hash of only the action payload and execution constraints. It is
    /// stable when the same logical operation is projected onto a new target ID.
    pub original_payload_hash: CanonicalRequestHash,
    pub operation_lineage_id: OperationLineageId,
}

impl IdempotencyAlias {
    pub fn validate_authenticated_tuple(&self) -> Result<(), ContractError> {
        self.original_authority_scope.validate()?;
        if self.original_target_id != self.original_authority_scope.target_id {
            return Err(ContractError::InvalidScope);
        }
        Ok(())
    }

    pub fn validate(&self, original_scope: &OriginalOperationScope) -> Result<(), ContractError> {
        original_scope.validate()?;
        if self.original_authority_scope != original_scope.authority
            || self.original_target_id != original_scope.authority.target_id
            || self.actor_id != original_scope.actor_id
        {
            return Err(ContractError::InvalidScope);
        }
        Ok(())
    }
}

/// Canonical JSON uses recursively sorted object keys and preserves array
/// order. It is the only encoding hashed by the transfer integrity contract.
pub fn canonical_json(value: &Value) -> Result<Vec<u8>, ContractError> {
    fn write(value: &Value, output: &mut Vec<u8>) -> Result<(), ContractError> {
        match value {
            Value::Null => output.extend_from_slice(b"null"),
            Value::Bool(value) => output.extend_from_slice(if *value { b"true" } else { b"false" }),
            Value::Number(value) => output.extend_from_slice(value.to_string().as_bytes()),
            Value::String(value) => {
                // `to_string` on a string includes its JSON quotes and escaping.
                output.extend_from_slice(
                    serde_json::to_string(value)
                        .map_err(|_| ContractError::InvalidRequest)?
                        .as_bytes(),
                );
            }
            Value::Array(values) => {
                output.push(b'[');
                for (index, value) in values.iter().enumerate() {
                    if index != 0 {
                        output.push(b',');
                    }
                    write(value, output)?;
                }
                output.push(b']');
            }
            Value::Object(values) => {
                output.push(b'{');
                let keys: std::collections::BTreeSet<_> = values.keys().collect();
                for (index, key) in keys.into_iter().enumerate() {
                    if index != 0 {
                        output.push(b',');
                    }
                    output.extend_from_slice(
                        serde_json::to_string(key)
                            .map_err(|_| ContractError::InvalidRequest)?
                            .as_bytes(),
                    );
                    output.push(b':');
                    write(&values[key], output)?;
                }
                output.push(b'}');
            }
        }
        Ok(())
    }
    let mut output = Vec::new();
    write(value, &mut output)?;
    request_bytes(&output)?;
    Ok(output)
}

pub fn hash_canonical_value(value: &Value) -> Result<Sha256, ContractError> {
    Ok(Sha256::from_bytes(
        Sha256Digest::digest(canonical_json(value)?).into(),
    ))
}

/// Hash the target-independent operation payload. Authority-scoped canonical
/// request hashes deliberately remain separate: a destination target changes
/// `target_id`, `control_direction`, and related identity fields without changing
/// the immutable operation payload that is transferred.
pub fn compute_original_payload_hash(
    action: &ActionPayload,
    preconditions: &[crate::phase1::action::ActionPrecondition],
    wait_predicate: &Option<crate::phase1::action::WaitPredicate>,
    postconditions: &[crate::phase1::action::ActionPostcondition],
    held_inputs: &[crate::phase1::action::HeldInputPlan],
    timeout_ms: u64,
) -> Result<CanonicalRequestHash, ContractError> {
    action.validate_bounds()?;
    collection(
        preconditions.len(),
        crate::phase1::bounds::MAX_COLLECTION_ITEMS,
    )?;
    collection(
        postconditions.len(),
        crate::phase1::bounds::MAX_COLLECTION_ITEMS,
    )?;
    collection(
        held_inputs.len(),
        crate::phase1::bounds::MAX_COLLECTION_ITEMS,
    )?;
    let value = serde_json::json!({
        "action": action,
        "preconditions": preconditions,
        "wait_predicate": wait_predicate,
        "postconditions": postconditions,
        "held_inputs": held_inputs,
        "timeout_ms": timeout_ms,
    });
    hash_canonical_value(&value).map(CanonicalRequestHash::from)
}

fn value_without_hash<T: Serialize>(value: &T, field: &str) -> Result<Value, ContractError> {
    let mut value = serde_json::to_value(value).map_err(|_| ContractError::InvalidRequest)?;
    value
        .as_object_mut()
        .ok_or(ContractError::InvalidRequest)?
        .remove(field);
    Ok(value)
}

pub fn compute_transferred_record_hash(
    record: &TransferredOperationRecord,
) -> Result<Sha256, ContractError> {
    hash_canonical_value(&value_without_hash(record, "record_hash")?)
}

pub fn compute_manifest_hash(manifest: &TransferManifest) -> Result<Sha256, ContractError> {
    let mut value = value_without_hash(manifest, "manifest_hash")?;
    let records = value
        .get_mut("records")
        .and_then(Value::as_array_mut)
        .ok_or(ContractError::InvalidRequest)?;
    for record in records {
        record
            .as_object_mut()
            .ok_or(ContractError::InvalidRequest)?
            .remove("record_hash");
    }
    hash_canonical_value(&value)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransferredOperationRecord {
    pub operation_lineage_id: OperationLineageId,
    pub alias: IdempotencyAlias,
    pub record: IdempotencyRecord,
    /// Complete authenticated source authority captured by the export boundary.
    pub source_authority_scope: AuthorityScope,
    pub effect_confirmation: EffectConfirmation,
    pub delivery_disposition: DeliveryDisposition,
    /// Complete set of held-input kinds that the destination must prove cleaned
    /// up before readiness. It is covered by this record's canonical hash.
    pub required_input_cleanup: BTreeSet<HeldInputKind>,
    pub record_hash: Sha256,
}

impl TransferredOperationRecord {
    pub fn validate(&self) -> Result<(), ContractError> {
        self.record.validate()?;
        self.alias.validate(&self.record.original_scope)?;
        collection(self.required_input_cleanup.len(), 64)?;
        if self.record_hash != compute_transferred_record_hash(self)? {
            return Err(ContractError::InvalidRequest);
        }
        if self.operation_lineage_id != self.alias.operation_lineage_id
            || self.alias.actor_id != self.record.actor_id
            || self.alias.idempotency_key != self.record.idempotency_key
            || self.alias.canonical_hash != self.record.canonical_hash
            || self.alias.original_target_id != self.record.original_scope.authority.target_id
            || self.source_authority_scope != self.alias.original_authority_scope
            || self.source_authority_scope != self.record.original_scope.authority
        {
            return Err(ContractError::InvalidScope);
        }
        if let Some(result) = &self.record.terminal_result
            && (result.effect_confirmation != self.effect_confirmation
                || result.delivery_disposition != self.delivery_disposition)
        {
            return Err(ContractError::InvalidResultTransition);
        }
        if let Some(result) = &self.record.target_terminal_result
            && (result.effect_confirmation != self.effect_confirmation
                || result.delivery_disposition != self.delivery_disposition)
        {
            return Err(ContractError::InvalidResultTransition);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum TransferOrientation {
    HostToPhone,
    PhoneToHost,
}

/// One-time directional authorization, independently revocable from pairing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DirectionalTransferGrant {
    pub grant_id: GrantId,
    pub pairing_id: PairingId,
    pub source_peer_id: PeerId,
    pub destination_peer_id: PeerId,
    pub target_lineage_id: TargetLineageId,
    pub source_target_id: TargetId,
    pub destination_target_id: TargetId,
    pub orientation: TransferOrientation,
    pub remote_principal_id: RemotePrincipalId,
    pub issued_at: TimestampMs,
    pub expires_at: TimestampMs,
}

impl DirectionalTransferGrant {
    pub fn validate(&self, manifest: &TransferManifest) -> Result<(), ContractError> {
        let expected_orientation = if is_phone_resident(&manifest.source.authority_scope)
            && is_host_mediated(&manifest.destination.authority_scope)
        {
            TransferOrientation::PhoneToHost
        } else if is_host_mediated(&manifest.source.authority_scope)
            && is_phone_resident(&manifest.destination.authority_scope)
        {
            TransferOrientation::HostToPhone
        } else {
            return Err(ContractError::InvalidScope);
        };
        let host_scope = if is_phone_resident(&manifest.source.authority_scope) {
            &manifest.destination.authority_scope
        } else {
            &manifest.source.authority_scope
        };
        if self.orientation != expected_orientation
            || self.pairing_id != manifest.pairing_id
            || host_scope.pairing_id.as_ref() != Some(&self.pairing_id)
            || host_scope.remote_principal_id.as_ref() != Some(&self.remote_principal_id)
            || self.source_peer_id != manifest.source.peer_id
            || self.destination_peer_id != manifest.destination.peer_id
            || self.target_lineage_id != manifest.target_lineage_id
            || self.source_target_id != manifest.source.target_id
            || self.destination_target_id != manifest.destination.target_id
            || self.issued_at >= self.expires_at
        {
            return Err(ContractError::InvalidScope);
        }
        Ok(())
    }
}

/// The host-mediated endpoint is the connected-phone view of the same logical
/// phone target. A local desktop-app target is not a transfer endpoint.
pub fn is_host_mediated(scope: &AuthorityScope) -> bool {
    scope.control_direction == ControlDirection::ConnectedPhone
}

pub fn is_phone_resident(scope: &AuthorityScope) -> bool {
    scope.control_direction == ControlDirection::LocalPhone
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransferManifest {
    pub schema_version: SchemaVersion,
    pub transfer_id: TransferId,
    pub target_lineage_id: TargetLineageId,
    pub pairing_id: PairingId,
    pub transfer_grant: DirectionalTransferGrant,
    pub source: TransferEndpoint,
    pub destination: TransferEndpoint,
    pub source_epoch: u64,
    pub destination_epoch: u64,
    pub retention_until: TimestampMs,
    pub record_count: u64,
    pub records: Vec<TransferredOperationRecord>,
    pub manifest_hash: Sha256,
    pub authenticated_by: PeerId,
}

impl TransferManifest {
    pub fn validate(&self) -> Result<(), ContractError> {
        crate::phase1::bounds::request_bytes(
            &serde_json::to_vec(self).map_err(|_| ContractError::InvalidRequest)?,
        )?;
        self.source.validate(&self.target_lineage_id)?;
        self.destination.validate(&self.target_lineage_id)?;
        if self.record_count == 0
            || self.record_count
                != u64::try_from(self.records.len()).map_err(|_| ContractError::InvalidRequest)?
        {
            return Err(ContractError::InvalidRequest);
        }
        if self.schema_version != SchemaVersion::PROTOCOL_V1
            || self.source.peer_id == self.destination.peer_id
            || self.source_epoch != self.source.epoch
            || self.destination_epoch != self.destination.epoch
            || self.authenticated_by != self.source.peer_id
        {
            return Err(ContractError::InvalidRequest);
        }
        self.transfer_grant.validate(self)?;
        let host_scope = if is_phone_resident(&self.source.authority_scope) {
            &self.destination.authority_scope
        } else {
            &self.source.authority_scope
        };
        validate_transfer_pairing_context(
            &self.pairing_id,
            host_scope
                .pairing_id
                .as_ref()
                .ok_or(ContractError::InvalidScope)?,
            true,
        )?;
        collection(
            self.records.len(),
            crate::phase1::bounds::MAX_TRANSFER_RECORDS,
        )?;
        if self.manifest_hash != compute_manifest_hash(self)? {
            return Err(ContractError::InvalidRequest);
        }
        let mut lineages = BTreeSet::new();
        let mut aliases = BTreeSet::new();
        let mut durable_tuples = BTreeSet::new();
        for item in &self.records {
            item.validate()?;
            let original = &item.record.original_scope;
            let key_scope = item.record.key_scope()?;
            let tuple =
                serde_json::to_string(&key_scope).map_err(|_| ContractError::InvalidRequest)?;
            if item.source_authority_scope != self.source.authority_scope
                || original.authority != self.source.authority_scope
                || original.authority.target_lineage_id != self.target_lineage_id
                || original.authority.target_id != self.source.target_id
                || !lineages.insert(item.operation_lineage_id.as_str().to_owned())
                || !aliases.insert(item.alias.alias_id.as_str().to_owned())
                || !durable_tuples.insert(tuple)
            {
                return Err(ContractError::InvalidScope);
            }
        }
        Ok(())
    }
}

/// Cryptographic verification is supplied by the owning authority. WP1 defines
/// the required boundary but deliberately does not select a signing mechanism.
pub trait TransferAuthenticator: Send + Sync {
    fn verify_manifest(&self, manifest: &TransferManifest) -> bool;
}

/// Durable evidence that the source epoch was sealed before export. Historical
/// session/claim/fence values are retained as facts and are never reopened.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceSealReceipt {
    pub transfer_id: TransferId,
    pub target_lineage_id: TargetLineageId,
    pub source_epoch: u64,
    pub session_id: SessionId,
    pub session_generation: SessionGeneration,
    pub claim_epoch: ClaimEpoch,
    pub fence_epoch: FenceEpoch,
    pub queued_work_rejected: bool,
    pub cancellation_requested_at: TimestampMs,
    pub held_input_cleanup_requested_at: TimestampMs,
    pub expected_input_cleanup: Vec<HeldInputKind>,
    pub sealed_at: TimestampMs,
}

impl SourceSealReceipt {
    pub fn validate(&self) -> Result<(), ContractError> {
        if self.source_epoch == 0
            || self.session_generation.get() == 0
            || self.claim_epoch.get() == 0
            || self.fence_epoch.get() == 0
            || !self.queued_work_rejected
            || self.cancellation_requested_at > self.sealed_at
            || self.held_input_cleanup_requested_at > self.sealed_at
        {
            return Err(ContractError::InvalidRequest);
        }
        collection(self.expected_input_cleanup.len(), 64)?;
        let mut cleanup = BTreeSet::new();
        if self
            .expected_input_cleanup
            .iter()
            .any(|kind| !cleanup.insert(*kind))
        {
            return Err(ContractError::InvalidRequest);
        }
        Ok(())
    }
}

/// Runtime observation from the destination authority, not a source assertion.
/// A destination epoch is fresh only for these exact nonzero session/claim/fence
/// generations and this backend instance. Re-observation after any generation or
/// backend change produces new evidence; source generations are unrelated.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DestinationGenerationEvidence {
    pub destination_epoch: u64,
    pub session_id: SessionId,
    pub session_generation: SessionGeneration,
    pub claim_id: ClaimId,
    pub claim_epoch: ClaimEpoch,
    pub fence_epoch: FenceEpoch,
    pub daemon_boot_id: BootId,
    pub daemon_instance_id: crate::phase1::identity::DaemonInstanceId,
    pub backend_instance_id: BackendInstanceId,
    pub observed_at: TimestampMs,
}

impl DestinationGenerationEvidence {
    pub fn validate(&self) -> Result<(), ContractError> {
        if self.destination_epoch == 0
            || self.session_generation.get() == 0
            || self.claim_epoch.get() == 0
            || self.fence_epoch.get() == 0
        {
            return Err(ContractError::InvalidRequest);
        }
        Ok(())
    }

    fn matches(
        &self,
        epoch: u64,
        session_id: &SessionId,
        session_generation: SessionGeneration,
        claim_id: &ClaimId,
        claim_epoch: ClaimEpoch,
        fence_epoch: FenceEpoch,
    ) -> bool {
        self.destination_epoch == epoch
            && &self.session_id == session_id
            && self.session_generation == session_generation
            && &self.claim_id == claim_id
            && self.claim_epoch == claim_epoch
            && self.fence_epoch == fence_epoch
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActivationReceipt {
    pub transfer_id: TransferId,
    pub manifest_hash: Sha256,
    pub destination_epoch: u64,
    pub session_id: SessionId,
    pub session_generation: SessionGeneration,
    pub claim_id: ClaimId,
    pub claim_epoch: ClaimEpoch,
    pub fence_epoch: FenceEpoch,
    pub generation_evidence: DestinationGenerationEvidence,
    pub authorization_nonce: Vec<u8>,
    /// Activation transition time in the source-ledger clock domain identified
    /// by the durable authorization; peer wall clocks are not directly compared.
    pub activated_at: TimestampMs,
    pub receipt_hash: Sha256,
}

impl ActivationReceipt {
    pub fn compute_hash(&self) -> Result<Sha256, ContractError> {
        hash_canonical_value(&value_without_hash(self, "receipt_hash")?)
    }

    pub fn validate(&self) -> Result<(), ContractError> {
        crate::phase1::bounds::proof(&self.authorization_nonce)?;
        self.generation_evidence.validate()?;
        if self.destination_epoch == 0
            || self.receipt_hash != self.compute_hash()?
            || self.activated_at < self.generation_evidence.observed_at
            || !self.generation_evidence.matches(
                self.destination_epoch,
                &self.session_id,
                self.session_generation,
                &self.claim_id,
                self.claim_epoch,
                self.fence_epoch,
            )
        {
            return Err(ContractError::InvalidRequest);
        }
        Ok(())
    }
}

/// Typed one-time activation authorization. Retrying the same authorization is
/// idempotent; a different nonce/manifest is a conflict, not a second commit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActivationAuthorization {
    pub transfer_id: TransferId,
    pub manifest_hash: Sha256,
    pub source_epoch: u64,
    pub destination_epoch: u64,
    pub destination_session_id: SessionId,
    pub destination_session_generation: SessionGeneration,
    pub claim_id: ClaimId,
    pub claim_epoch: ClaimEpoch,
    pub fence_epoch: FenceEpoch,
    pub generation_evidence: DestinationGenerationEvidence,
    pub nonce: Vec<u8>,
    /// Durable authorization issuance time in the source ledger's transition
    /// clock domain. Destination receipts must carry timestamps in this same
    /// domain; unsynchronized peer wall clocks are not comparable evidence.
    pub issued_at: TimestampMs,
    pub expires_at: TimestampMs,
    pub authorization_hash: Sha256,
}

impl ActivationAuthorization {
    pub fn compute_hash(&self) -> Result<Sha256, ContractError> {
        hash_canonical_value(&value_without_hash(self, "authorization_hash")?)
    }

    /// Durable integrity is independent from wall-clock expiry: a receipt
    /// committed before expiry remains valid when read after expiry.
    pub fn validate_integrity(&self, record: &TransferRecord) -> Result<(), ContractError> {
        crate::phase1::bounds::proof(&self.nonce)?;
        self.generation_evidence.validate()?;
        if self.transfer_id != record.transfer_id
            || self.manifest_hash != record.manifest_hash.ok_or(ContractError::InvalidRequest)?
            || self.source_epoch != record.source.epoch
            || self.destination_epoch != record.destination.epoch
            || self.source_epoch == 0
            || self.destination_epoch == 0
            || !self.generation_evidence.matches(
                self.destination_epoch,
                &self.destination_session_id,
                self.destination_session_generation,
                &self.claim_id,
                self.claim_epoch,
                self.fence_epoch,
            )
            || self.authorization_hash != self.compute_hash()?
        {
            return Err(ContractError::InvalidScope);
        }
        Ok(())
    }

    /// Validate a new authorization at its issuance boundary. Exact retries are
    /// handled by [`authorize_activation`] and do not create a second token.
    pub fn validate_for_authorization(
        &self,
        record: &TransferRecord,
        now: TimestampMs,
    ) -> Result<(), ContractError> {
        self.validate_integrity(record)?;
        if !matches!(
            record.phase,
            TransferPhase::Staged | TransferPhase::CommitAuthorized
        ) {
            return Err(ContractError::InvalidResultTransition);
        }
        if record
            .activation_authorization
            .as_ref()
            .is_some_and(|existing| existing != self)
        {
            return Err(ContractError::InvalidRequest);
        }
        if record.phase == TransferPhase::Staged {
            let seal = record
                .source_seal
                .as_ref()
                .ok_or(ContractError::InvalidRequest)?;
            let manifest = record
                .frozen_manifest
                .as_ref()
                .ok_or(ContractError::InvalidRequest)?;
            if self.issued_at != now
                || self.issued_at < seal.sealed_at
                || self.generation_evidence.observed_at > self.issued_at
                || self.generation_evidence.observed_at < record.updated_at
                || self.issued_at >= self.expires_at
                || self.issued_at >= manifest.transfer_grant.expires_at
            {
                return Err(ContractError::InvalidRequest);
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum ActivationStatus {
    NotAuthorized,
    Committed,
    OutcomeUnknown,
    Aborted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActivationStatusReply {
    pub transfer_id: TransferId,
    pub status: ActivationStatus,
    pub receipt: Option<ActivationReceipt>,
    pub recovery_action: TransferRecoveryAction,
}

impl ActivationStatusReply {
    pub fn validate(&self) -> Result<(), ContractError> {
        if let Some(receipt) = &self.receipt {
            receipt.validate()?;
            if receipt.transfer_id != self.transfer_id || self.status != ActivationStatus::Committed
            {
                return Err(ContractError::InvalidScope);
            }
        }
        let allowed_recovery = match self.status {
            ActivationStatus::NotAuthorized => matches!(
                self.recovery_action,
                TransferRecoveryAction::ResumeSourceSeal
                    | TransferRecoveryAction::ReconcileAndExport
                    | TransferRecoveryAction::ResumeCompleteExport
                    | TransferRecoveryAction::ResumeStagingSameManifest
            ),
            ActivationStatus::OutcomeUnknown => {
                self.recovery_action == TransferRecoveryAction::ResolveActivationCommit
            }
            ActivationStatus::Committed => {
                self.receipt.is_some()
                    && matches!(
                        self.recovery_action,
                        TransferRecoveryAction::RevalidateDestinationBeforeReady
                            | TransferRecoveryAction::DestinationAuthority
                    )
            }
            ActivationStatus::Aborted => {
                self.receipt.is_none()
                    && self.recovery_action
                        == TransferRecoveryAction::ResumeSourceOnlyWithProofNoActivation
            }
        };
        if !allowed_recovery {
            return Err(ContractError::InvalidScope);
        }
        Ok(())
    }
}

/// Proof that abort happened before activation, with a fresh source epoch that
/// prevents the sealed generation from being reused.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransferAbortProof {
    pub transfer_id: TransferId,
    /// `None` only when abort is proven before a manifest was frozen.
    pub manifest_hash: Option<Sha256>,
    pub source_seal: SourceSealReceipt,
    pub fresh_source_epoch: u64,
    pub fresh_session_generation: SessionGeneration,
    pub fresh_claim_epoch: ClaimEpoch,
    pub fresh_fence_epoch: FenceEpoch,
    pub aborted_at: TimestampMs,
}

impl TransferAbortProof {
    /// Validate the proof against a record that is still pre-activation. This is
    /// the public request-boundary check; attaching it produces an `Aborted`
    /// record which is checked again by [`TransferRecord::validate`].
    pub fn validate_pre_activation(&self, record: &TransferRecord) -> Result<(), ContractError> {
        self.validate_source_facts(record)?;
        if record.activation_authorization.is_some()
            || record.activation_receipt.is_some()
            || !matches!(
                record.phase,
                TransferPhase::SourceSealed
                    | TransferPhase::Reconciled
                    | TransferPhase::Exported
                    | TransferPhase::Staged
            )
        {
            return Err(ContractError::InvalidResultTransition);
        }
        Ok(())
    }

    fn validate_source_facts(&self, record: &TransferRecord) -> Result<(), ContractError> {
        self.source_seal.validate()?;
        if self.transfer_id != record.transfer_id
            || self.manifest_hash != record.manifest_hash
            || self.source_seal.transfer_id != self.transfer_id
            || self.source_seal.target_lineage_id != record.target_lineage_id
            || self.source_seal.source_epoch != record.source.epoch
            || self.fresh_source_epoch <= record.source.epoch
            || self.fresh_session_generation <= self.source_seal.session_generation
            || self.fresh_claim_epoch <= self.source_seal.claim_epoch
            || self.fresh_fence_epoch <= self.source_seal.fence_epoch
            || self.aborted_at < self.source_seal.sealed_at
        {
            return Err(ContractError::InvalidScope);
        }
        Ok(())
    }

    pub fn validate(&self, record: &TransferRecord) -> Result<(), ContractError> {
        self.validate_source_facts(record)?;
        if record.phase != TransferPhase::Aborted
            || record.activation_authorization.is_some()
            || record.activation_receipt.is_some()
        {
            return Err(ContractError::InvalidResultTransition);
        }
        Ok(())
    }
}

/// Durable destination readiness evidence. `active` grants retained-key status
/// only; `ready` requires every check below and fresh authority generations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DestinationReadinessReceipt {
    pub transfer_id: TransferId,
    pub manifest_hash: Sha256,
    pub destination_epoch: u64,
    pub session_id: SessionId,
    pub session_generation: SessionGeneration,
    pub claim_id: ClaimId,
    pub claim_epoch: ClaimEpoch,
    pub fence_epoch: FenceEpoch,
    pub generation_evidence: DestinationGenerationEvidence,
    pub backend_identity_revalidated: bool,
    pub backend_exclusive: bool,
    pub permissions_revalidated: bool,
    pub audit_checked: bool,
    pub expected_input_cleanup: Vec<HeldInputKind>,
    pub held_input_cleanup: Vec<InputCleanupResult>,
    pub ready_at: TimestampMs,
}

impl DestinationReadinessReceipt {
    pub fn validate(&self) -> Result<(), ContractError> {
        self.generation_evidence.validate()?;
        if self.destination_epoch == 0
            || self.ready_at < self.generation_evidence.observed_at
            || !self.generation_evidence.matches(
                self.destination_epoch,
                &self.session_id,
                self.session_generation,
                &self.claim_id,
                self.claim_epoch,
                self.fence_epoch,
            )
            || !self.backend_identity_revalidated
            || !self.backend_exclusive
            || !self.permissions_revalidated
            || !self.audit_checked
        {
            return Err(ContractError::InvalidRequest);
        }
        collection(self.expected_input_cleanup.len(), 64)?;
        collection(self.held_input_cleanup.len(), 64)?;
        let expected: BTreeSet<_> = self.expected_input_cleanup.iter().copied().collect();
        if expected.len() != self.expected_input_cleanup.len() {
            return Err(ContractError::InvalidRequest);
        }
        let mut observed = BTreeSet::new();
        for cleanup in &self.held_input_cleanup {
            cleanup.validate()?;
            if cleanup.outcome != crate::phase1::action::InputCleanupOutcome::Confirmed
                || !observed.insert(cleanup.kind)
            {
                return Err(ContractError::InvalidRequest);
            }
        }
        if observed != expected {
            return Err(ContractError::InvalidRequest);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransferRecord {
    pub transfer_id: TransferId,
    pub target_lineage_id: TargetLineageId,
    pub source: TransferEndpoint,
    pub destination: TransferEndpoint,
    pub phase: TransferPhase,
    pub manifest_hash: Option<Sha256>,
    pub record_count: Option<u64>,
    pub retention_until: TimestampMs,
    pub source_seal: Option<SourceSealReceipt>,
    pub frozen_manifest: Option<TransferManifest>,
    pub activation_authorization: Option<ActivationAuthorization>,
    pub activation_receipt: Option<ActivationReceipt>,
    pub readiness_receipt: Option<DestinationReadinessReceipt>,
    pub abort_proof: Option<TransferAbortProof>,
    pub updated_at: TimestampMs,
}

impl TransferRecord {
    pub fn validate(&self) -> Result<(), ContractError> {
        self.source.validate(&self.target_lineage_id)?;
        self.destination.validate(&self.target_lineage_id)?;
        if self.source.peer_id == self.destination.peer_id
            || !((is_host_mediated(&self.source.authority_scope)
                && is_phone_resident(&self.destination.authority_scope))
                || (is_phone_resident(&self.source.authority_scope)
                    && is_host_mediated(&self.destination.authority_scope)))
        {
            return Err(ContractError::InvalidScope);
        }
        let manifest_required = matches!(
            self.phase,
            TransferPhase::Reconciled
                | TransferPhase::Exported
                | TransferPhase::Staged
                | TransferPhase::CommitAuthorized
                | TransferPhase::Active
                | TransferPhase::Ready
                | TransferPhase::Completed
        );
        let manifest_fields_consistent = self.manifest_hash.is_some()
            == self.record_count.is_some()
            && self.manifest_hash.is_some() == self.frozen_manifest.is_some();
        if (manifest_required && !manifest_fields_consistent)
            || (matches!(
                self.phase,
                TransferPhase::Requested | TransferPhase::SourceSealed
            ) && self.manifest_hash.is_some())
            || (self.phase == TransferPhase::Aborted && !manifest_fields_consistent)
        {
            return Err(ContractError::InvalidRequest);
        }
        if let Some(manifest) = &self.frozen_manifest {
            manifest.validate()?;
            if manifest.transfer_id != self.transfer_id
                || manifest.target_lineage_id != self.target_lineage_id
                || manifest.source != self.source
                || manifest.destination != self.destination
                || Some(manifest.manifest_hash) != self.manifest_hash
                || Some(manifest.record_count) != self.record_count
            {
                return Err(ContractError::InvalidScope);
            }
        }
        let needs_source_seal = matches!(
            self.phase,
            TransferPhase::SourceSealed
                | TransferPhase::Reconciled
                | TransferPhase::Exported
                | TransferPhase::Staged
                | TransferPhase::CommitAuthorized
                | TransferPhase::Active
                | TransferPhase::Ready
                | TransferPhase::Completed
                | TransferPhase::Aborted
        );
        if needs_source_seal != self.source_seal.is_some() {
            return Err(ContractError::InvalidRequest);
        }
        let needs_activation = matches!(
            self.phase,
            TransferPhase::Active | TransferPhase::Ready | TransferPhase::Completed
        );
        if needs_activation != self.activation_receipt.is_some() {
            return Err(ContractError::InvalidRequest);
        }
        let needs_authorization = matches!(
            self.phase,
            TransferPhase::CommitAuthorized
                | TransferPhase::Active
                | TransferPhase::Ready
                | TransferPhase::Completed
        );
        if needs_authorization != self.activation_authorization.is_some() {
            return Err(ContractError::InvalidRequest);
        }
        if let Some(authorization) = &self.activation_authorization {
            authorization.validate_integrity(self)?;
            if authorization.issued_at >= authorization.expires_at
                || authorization.generation_evidence.observed_at > authorization.issued_at
            {
                return Err(ContractError::InvalidRequest);
            }
        }
        if self.phase == TransferPhase::Aborted && self.abort_proof.is_none() {
            return Err(ContractError::InvalidRequest);
        }
        if self.phase != TransferPhase::Aborted && self.abort_proof.is_some() {
            return Err(ContractError::InvalidRequest);
        }
        let needs_readiness = matches!(self.phase, TransferPhase::Ready | TransferPhase::Completed);
        if needs_readiness != self.readiness_receipt.is_some() {
            return Err(ContractError::InvalidRequest);
        }
        if let Some(seal) = &self.source_seal {
            seal.validate()?;
            if seal.transfer_id != self.transfer_id
                || seal.target_lineage_id != self.target_lineage_id
                || seal.source_epoch != self.source.epoch
                || seal.sealed_at > self.updated_at
            {
                return Err(ContractError::InvalidScope);
            }
        }
        if let (Some(manifest), Some(seal)) = (&self.frozen_manifest, &self.source_seal) {
            let mut required_cleanup = BTreeSet::new();
            for item in &manifest.records {
                required_cleanup.extend(item.required_input_cleanup.iter().copied());
            }
            let sealed_cleanup: BTreeSet<_> = seal.expected_input_cleanup.iter().copied().collect();
            if required_cleanup != sealed_cleanup {
                return Err(ContractError::InvalidScope);
            }
        }
        if let Some(receipt) = &self.activation_receipt {
            receipt.validate()?;
            let authorization = self
                .activation_authorization
                .as_ref()
                .ok_or(ContractError::InvalidRequest)?;
            if receipt.transfer_id != self.transfer_id
                || Some(receipt.manifest_hash) != self.manifest_hash
                || receipt.destination_epoch != self.destination.epoch
                || receipt.session_id != authorization.destination_session_id
                || receipt.session_generation != authorization.destination_session_generation
                || receipt.claim_id != authorization.claim_id
                || receipt.claim_epoch != authorization.claim_epoch
                || receipt.fence_epoch != authorization.fence_epoch
                || receipt.generation_evidence != authorization.generation_evidence
                || receipt.authorization_nonce != authorization.nonce
                || receipt.activated_at < authorization.issued_at
                || receipt.activated_at
                    < self
                        .source_seal
                        .as_ref()
                        .ok_or(ContractError::InvalidRequest)?
                        .sealed_at
                || receipt.activated_at >= authorization.expires_at
                || receipt.activated_at > self.updated_at
            {
                return Err(ContractError::InvalidScope);
            }
        }
        if let Some(readiness) = &self.readiness_receipt {
            readiness.validate()?;
            let activation = self
                .activation_receipt
                .as_ref()
                .ok_or(ContractError::InvalidRequest)?;
            let seal = self
                .source_seal
                .as_ref()
                .ok_or(ContractError::InvalidRequest)?;
            if readiness.transfer_id != self.transfer_id
                || Some(readiness.manifest_hash) != self.manifest_hash
                || readiness.destination_epoch != self.destination.epoch
                || readiness.session_id != activation.session_id
                || readiness.session_generation != activation.session_generation
                || readiness.claim_id != activation.claim_id
                || readiness.claim_epoch != activation.claim_epoch
                || readiness.fence_epoch != activation.fence_epoch
                || readiness.generation_evidence != activation.generation_evidence
                || readiness.expected_input_cleanup != seal.expected_input_cleanup
                || readiness.ready_at < activation.activated_at
                || readiness.ready_at > self.updated_at
            {
                return Err(ContractError::InvalidScope);
            }
        }
        if let Some(proof) = &self.abort_proof {
            proof.validate(self)?;
        }
        Ok(())
    }

    pub const fn ledger_owner(&self) -> TransferLedgerOwner {
        match self.phase {
            TransferPhase::Active | TransferPhase::Ready | TransferPhase::Completed => {
                TransferLedgerOwner::Destination
            }
            TransferPhase::Requested
            | TransferPhase::SourceSealed
            | TransferPhase::Reconciled
            | TransferPhase::Exported
            | TransferPhase::Staged
            | TransferPhase::CommitAuthorized
            | TransferPhase::Aborted => TransferLedgerOwner::Source,
        }
    }

    /// Whether the current authority may admit a new mutation/dispatch.
    /// Already admitted source work may finish only in `requested`.
    pub const fn mutation_allowed(&self) -> bool {
        matches!(self.phase, TransferPhase::Ready | TransferPhase::Completed)
    }

    pub const fn admitted_work_may_finish(&self) -> bool {
        matches!(
            self.phase,
            TransferPhase::Requested | TransferPhase::Ready | TransferPhase::Completed
        )
    }

    pub const fn recovery_action(&self) -> TransferRecoveryAction {
        match self.phase {
            TransferPhase::Requested => TransferRecoveryAction::ResumeSourceSeal,
            TransferPhase::SourceSealed | TransferPhase::Reconciled => {
                TransferRecoveryAction::ReconcileAndExport
            }
            TransferPhase::Exported => TransferRecoveryAction::ResumeCompleteExport,
            TransferPhase::Staged => TransferRecoveryAction::ResumeStagingSameManifest,
            TransferPhase::CommitAuthorized => TransferRecoveryAction::ResolveActivationCommit,
            TransferPhase::Active => TransferRecoveryAction::RevalidateDestinationBeforeReady,
            TransferPhase::Ready | TransferPhase::Completed => {
                TransferRecoveryAction::DestinationAuthority
            }
            TransferPhase::Aborted => TransferRecoveryAction::ResumeSourceOnlyWithProofNoActivation,
        }
    }

    pub fn validate_transition(&self, next: TransferPhase) -> Result<(), ContractError> {
        if self.phase == next {
            return Ok(());
        }
        let allowed = matches!(
            (self.phase, next),
            (TransferPhase::Requested, TransferPhase::SourceSealed)
                | (
                    TransferPhase::SourceSealed
                        | TransferPhase::Reconciled
                        | TransferPhase::Exported
                        | TransferPhase::Staged,
                    TransferPhase::Aborted
                )
                | (TransferPhase::SourceSealed, TransferPhase::Reconciled)
                | (TransferPhase::Reconciled, TransferPhase::Exported)
                | (TransferPhase::Exported, TransferPhase::Staged)
                | (TransferPhase::Staged, TransferPhase::CommitAuthorized)
                | (TransferPhase::CommitAuthorized, TransferPhase::Active)
                | (TransferPhase::Active, TransferPhase::Ready)
                | (TransferPhase::Ready, TransferPhase::Completed)
        );
        if allowed {
            Ok(())
        } else {
            Err(ContractError::InvalidResultTransition)
        }
    }
}

/// Crash-safe activation authorization. An exact retry returns the durable
/// record; a changed nonce/hash is rejected and can never create a second commit.
pub fn authorize_activation(
    record: &TransferRecord,
    authorization: ActivationAuthorization,
    now: TimestampMs,
) -> Result<TransferRecord, ContractError> {
    record.validate()?;
    if now < record.updated_at {
        return Err(ContractError::InvalidResultTransition);
    }
    if let Some(existing) = &record.activation_authorization {
        if existing != &authorization {
            return Err(ContractError::InvalidRequest);
        }
        return Ok(record.clone());
    }
    if record.phase != TransferPhase::Staged {
        return Err(ContractError::InvalidResultTransition);
    }
    authorization.validate_for_authorization(record, now)?;
    let mut next = record.clone();
    next.phase = TransferPhase::CommitAuthorized;
    next.activation_authorization = Some(authorization);
    next.updated_at = now;
    next.validate()?;
    Ok(next)
}

/// Attach the durable destination receipt after activation. Repeating the same
/// receipt is idempotent; a different receipt is a conflict and never dispatches
/// or commits source work a second time.
pub fn commit_activation(
    record: &TransferRecord,
    receipt: ActivationReceipt,
    now: TimestampMs,
) -> Result<TransferRecord, ContractError> {
    record.validate()?;
    if now < record.updated_at {
        return Err(ContractError::InvalidResultTransition);
    }
    if let Some(existing) = &record.activation_receipt {
        if existing != &receipt {
            return Err(ContractError::InvalidRequest);
        }
        return Ok(record.clone());
    }
    if record.phase != TransferPhase::CommitAuthorized || receipt.activated_at > now {
        return Err(ContractError::InvalidResultTransition);
    }
    receipt.validate()?;
    let mut next = record.clone();
    next.phase = TransferPhase::Active;
    next.activation_receipt = Some(receipt);
    next.updated_at = now;
    next.validate()?;
    Ok(next)
}

/// Transition from retained-key-only `active` to mutation-capable `ready` only
/// after complete, fresh cleanup and readiness evidence has been recorded.
pub fn mark_destination_ready(
    record: &TransferRecord,
    readiness: DestinationReadinessReceipt,
    now: TimestampMs,
) -> Result<TransferRecord, ContractError> {
    record.validate()?;
    if now < record.updated_at {
        return Err(ContractError::InvalidResultTransition);
    }
    if let Some(existing) = &record.readiness_receipt {
        if existing != &readiness {
            return Err(ContractError::InvalidRequest);
        }
        return Ok(record.clone());
    }
    if record.phase != TransferPhase::Active || readiness.ready_at > now {
        return Err(ContractError::InvalidResultTransition);
    }
    readiness.validate()?;
    let mut next = record.clone();
    next.phase = TransferPhase::Ready;
    next.readiness_receipt = Some(readiness);
    next.updated_at = now;
    next.validate()?;
    Ok(next)
}

/// Abort only before activation, with a durable source seal/proof and a fresh
/// source epoch. This function has no activation or source-dispatch side effect.
pub fn abort_transfer(
    record: &TransferRecord,
    proof: TransferAbortProof,
    now: TimestampMs,
) -> Result<TransferRecord, ContractError> {
    record.validate()?;
    if now < record.updated_at {
        return Err(ContractError::InvalidResultTransition);
    }
    if let Some(existing) = &record.abort_proof {
        if existing != &proof {
            return Err(ContractError::InvalidRequest);
        }
        return Ok(record.clone());
    }
    proof.validate_pre_activation(record)?;
    if proof.aborted_at > now {
        return Err(ContractError::InvalidRequest);
    }
    let mut next = record.clone();
    next.phase = TransferPhase::Aborted;
    next.abort_proof = Some(proof);
    next.updated_at = now;
    next.validate()?;
    Ok(next)
}

/// Resolve a lost activation acknowledgement solely from the durable receipt.
/// This function has no dispatch or commit side effect.
pub fn resolve_activation_commit(
    record: &TransferRecord,
) -> Result<ActivationStatusReply, ContractError> {
    record.validate()?;
    let status = if record.phase == TransferPhase::Aborted {
        ActivationStatus::Aborted
    } else if record.activation_receipt.is_some() {
        ActivationStatus::Committed
    } else if record.activation_authorization.is_some() {
        ActivationStatus::OutcomeUnknown
    } else {
        ActivationStatus::NotAuthorized
    };
    let reply = ActivationStatusReply {
        transfer_id: record.transfer_id.clone(),
        status,
        receipt: record.activation_receipt.clone(),
        recovery_action: record.recovery_action(),
    };
    reply.validate()?;
    Ok(reply)
}

/// Atomically attach the source seal. No admitted work is dispatched and the
/// source remains the sole ledger owner through activation authorization.
pub fn seal_transfer_source(
    record: &TransferRecord,
    seal: SourceSealReceipt,
    now: TimestampMs,
) -> Result<TransferRecord, ContractError> {
    record.validate()?;
    if let Some(existing) = &record.source_seal {
        return if existing == &seal && now >= record.updated_at {
            Ok(record.clone())
        } else {
            Err(ContractError::InvalidRequest)
        };
    }
    if record.phase != TransferPhase::Requested || now < record.updated_at || seal.sealed_at > now {
        return Err(ContractError::InvalidResultTransition);
    }
    seal.validate()?;
    if seal.transfer_id != record.transfer_id
        || seal.target_lineage_id != record.target_lineage_id
        || seal.source_epoch != record.source.epoch
        || seal.session_generation.get() == 0
        || seal.claim_epoch.get() == 0
        || seal.fence_epoch.get() == 0
    {
        return Err(ContractError::InvalidScope);
    }
    let mut next = record.clone();
    next.phase = TransferPhase::SourceSealed;
    next.source_seal = Some(seal);
    next.updated_at = now;
    next.validate()?;
    Ok(next)
}

/// Atomically freeze and reconcile the exact manifest covered by the source seal.
pub fn reconcile_transfer_manifest(
    record: &TransferRecord,
    manifest: TransferManifest,
    now: TimestampMs,
) -> Result<TransferRecord, ContractError> {
    record.validate()?;
    if let Some(existing) = &record.frozen_manifest {
        return if existing == &manifest && now >= record.updated_at {
            Ok(record.clone())
        } else {
            Err(ContractError::InvalidRequest)
        };
    }
    if record.phase != TransferPhase::SourceSealed || now < record.updated_at {
        return Err(ContractError::InvalidResultTransition);
    }
    manifest.validate()?;
    let seal = record
        .source_seal
        .as_ref()
        .ok_or(ContractError::InvalidScope)?;
    let cleanup: BTreeSet<_> = manifest
        .records
        .iter()
        .flat_map(|item| item.required_input_cleanup.iter().copied())
        .collect();
    if manifest.transfer_id != record.transfer_id
        || manifest.target_lineage_id != record.target_lineage_id
        || manifest.source != record.source
        || manifest.destination != record.destination
        || manifest.source_epoch != seal.source_epoch
        || seal
            .expected_input_cleanup
            .iter()
            .copied()
            .collect::<BTreeSet<_>>()
            != cleanup
    {
        return Err(ContractError::InvalidScope);
    }
    let mut next = record.clone();
    next.phase = TransferPhase::Reconciled;
    next.manifest_hash = Some(manifest.manifest_hash);
    next.record_count = Some(manifest.record_count);
    next.frozen_manifest = Some(manifest);
    next.updated_at = now;
    next.validate()?;
    Ok(next)
}

/// Apply a validated phase transition without dispatching source work. Same
/// phase retries are idempotent; source seal and reconciliation have dedicated
/// evidence-bearing APIs. Abort requires a durable pre-activation proof.
pub fn apply_transfer_transition(
    record: &TransferRecord,
    next_phase: TransferPhase,
    now: TimestampMs,
) -> Result<TransferRecord, ContractError> {
    record.validate()?;
    record.validate_transition(next_phase)?;
    if now < record.updated_at {
        return Err(ContractError::InvalidResultTransition);
    }
    if record.phase == next_phase {
        return Ok(record.clone());
    }
    if matches!(
        next_phase,
        TransferPhase::SourceSealed | TransferPhase::Reconciled | TransferPhase::Aborted
    ) {
        return Err(ContractError::InvalidRequest);
    }
    let mut next = record.clone();
    next.phase = next_phase;
    next.updated_at = now;
    next.validate()?;
    Ok(next)
}

/// Authority-observed pairing/grant context. A manifest cannot authenticate its
/// own grant: the importing authority compares this exact expected grant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransferAuthenticationContext {
    pub pairing_id: PairingId,
    pub expected_grant: DirectionalTransferGrant,
    pub authenticated_at: TimestampMs,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StagedTransfer {
    pub manifest: TransferManifest,
    pub pairing_id: PairingId,
    pub authenticated_at: TimestampMs,
}

impl StagedTransfer {
    pub fn validate(&self) -> Result<(), ContractError> {
        self.manifest.validate()?;
        if self.pairing_id != self.manifest.pairing_id
            || self.authenticated_at < self.manifest.transfer_grant.issued_at
            || self.authenticated_at >= self.manifest.transfer_grant.expires_at
        {
            return Err(ContractError::InvalidScope);
        }
        Ok(())
    }
}

/// Validate exact bytes/hashes, pairing, directional grant, orientation and
/// authentication at the import boundary. Staging retains the same manifest.
pub fn stage_authenticated_manifest(
    manifest: &TransferManifest,
    authenticator: &dyn TransferAuthenticator,
    context: &TransferAuthenticationContext,
) -> Result<StagedTransfer, ErrorCode> {
    validate_authenticated_manifest(manifest, authenticator, context)?;
    Ok(StagedTransfer {
        manifest: manifest.clone(),
        pairing_id: context.pairing_id.clone(),
        authenticated_at: context.authenticated_at,
    })
}

pub fn validate_authenticated_manifest(
    manifest: &TransferManifest,
    authenticator: &dyn TransferAuthenticator,
    context: &TransferAuthenticationContext,
) -> Result<(), ErrorCode> {
    manifest
        .validate()
        .map_err(|_| ErrorCode::TransferIncomplete)?;
    if manifest.pairing_id != context.pairing_id
        || manifest.transfer_grant != context.expected_grant
        || context.authenticated_at < manifest.transfer_grant.issued_at
        || context.authenticated_at >= manifest.transfer_grant.expires_at
    {
        return Err(ErrorCode::TransferRejected);
    }
    if !authenticator.verify_manifest(manifest) {
        return Err(ErrorCode::TransferRejected);
    }
    Ok(())
}

/// Authority-supplied authorization to project one immutable operation lineage
/// onto a different target ID. A matching lineage string alone is not authority.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DestinationAliasAuthorization {
    pub pairing_id: PairingId,
    pub operation_lineage_id: OperationLineageId,
    pub original_target_id: TargetId,
    pub destination_target_id: TargetId,
    pub transfer_grant: DirectionalTransferGrant,
    pub authorized_at: TimestampMs,
}

impl DestinationAliasAuthorization {
    pub fn validate(
        &self,
        alias: &IdempotencyAlias,
        destination: &AuthorityScope,
    ) -> Result<(), ContractError> {
        alias.validate_authenticated_tuple()?;
        destination.validate()?;
        let source = &alias.original_authority_scope;
        let host_scope = if is_host_mediated(source) {
            source
        } else if is_phone_resident(source) {
            destination
        } else {
            return Err(ContractError::InvalidScope);
        };
        let expected_orientation = if is_host_mediated(source) && is_phone_resident(destination) {
            TransferOrientation::HostToPhone
        } else if is_phone_resident(source) && is_host_mediated(destination) {
            TransferOrientation::PhoneToHost
        } else {
            return Err(ContractError::InvalidScope);
        };
        let grant = &self.transfer_grant;
        if self.operation_lineage_id != alias.operation_lineage_id
            || self.original_target_id != alias.original_target_id
            || destination.target_id != self.destination_target_id
            || (is_host_mediated(source)
                && (source.target_kind != TargetKind::ConnectedPhone
                    || destination.target_kind != TargetKind::PhoneAppSurface))
            || (is_phone_resident(source)
                && (source.target_kind != TargetKind::PhoneAppSurface
                    || destination.target_kind != TargetKind::ConnectedPhone))
            || host_scope.pairing_id.as_ref() != Some(&self.pairing_id)
            || host_scope.remote_principal_id.as_ref() != Some(&grant.remote_principal_id)
            || host_scope.origin_peer_id.as_ref()
                != Some(if is_host_mediated(source) {
                    &grant.source_peer_id
                } else {
                    &grant.destination_peer_id
                })
            || grant.pairing_id != self.pairing_id
            || grant.target_lineage_id != source.target_lineage_id
            || grant.source_target_id != source.target_id
            || grant.destination_target_id != destination.target_id
            || grant.orientation != expected_orientation
            || self.authorized_at < grant.issued_at
            || self.authorized_at >= grant.expires_at
        {
            return Err(ContractError::InvalidScope);
        }
        Ok(())
    }
}

/// Immutable original tuple plus its authorized destination projection. The
/// original target and payload hash never change; only lookup scope is projected.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DestinationAliasProjection {
    pub original_alias_id: IdempotencyAliasId,
    pub destination_authority_scope: AuthorityScope,
    pub destination_target_id: TargetId,
    pub original_payload_hash: CanonicalRequestHash,
    pub authorization: DestinationAliasAuthorization,
}

impl DestinationAliasProjection {
    pub fn validate(&self, alias: &IdempotencyAlias) -> Result<(), ContractError> {
        alias.validate_authenticated_tuple()?;
        self.destination_authority_scope.validate()?;
        self.authorization
            .validate(alias, &self.destination_authority_scope)?;
        if self.destination_authority_scope.target_id != self.destination_target_id
            || self.destination_authority_scope.target_lineage_id
                != alias.original_authority_scope.target_lineage_id
            || self.original_payload_hash != alias.original_payload_hash
        {
            return Err(ContractError::InvalidScope);
        }
        Ok(())
    }
}

/// Pure destination lookup result. No variant authorizes redispatch: retained
/// results are returned verbatim, unknown outcomes require reconciliation, and
/// a same-key/different-payload request is a conflict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DestinationAliasResolution {
    RetainedResult {
        original_alias_id: IdempotencyAliasId,
        record: IdempotencyRecord,
    },
    OutcomeUnknown {
        original_alias_id: IdempotencyAliasId,
        record: IdempotencyRecord,
    },
    Conflict {
        original_alias_id: IdempotencyAliasId,
    },
}

/// The caller supplies the durable record associated with the authenticated
/// alias. Keeping it explicit avoids treating an alias as proof of a result.
/// Destination-local retry identity. `canonical_hash` is scoped to the current
/// destination target and may differ from the original request hash;
/// `payload_hash` is the immutable, target-independent comparison identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DestinationRetryIdentity {
    pub destination_target_id: TargetId,
    pub destination_scope: AuthorityScope,
    pub actor_id: ActorId,
    pub idempotency_key: IdempotencyKey,
    pub canonical_hash: CanonicalRequestHash,
    pub payload_hash: CanonicalRequestHash,
}

impl DestinationRetryIdentity {
    pub fn validate(&self, alias: &IdempotencyAlias) -> Result<(), ContractError> {
        self.destination_scope.validate()?;
        if self.destination_scope.target_id != self.destination_target_id
            || self.destination_scope.target_lineage_id
                != alias.original_authority_scope.target_lineage_id
            || self.actor_id != alias.actor_id
            || self.idempotency_key != alias.idempotency_key
        {
            return Err(ContractError::InvalidScope);
        }
        Ok(())
    }
}

pub fn resolve_destination_alias_with_record(
    alias: &IdempotencyAlias,
    record: &IdempotencyRecord,
    retry: &DestinationRetryIdentity,
    authorization: &DestinationAliasAuthorization,
) -> Result<DestinationAliasResolution, ContractError> {
    record.validate()?;
    alias.validate(&record.original_scope)?;
    let projection = DestinationAliasProjection {
        original_alias_id: alias.alias_id.clone(),
        destination_authority_scope: retry.destination_scope.clone(),
        destination_target_id: retry.destination_target_id.clone(),
        original_payload_hash: alias.original_payload_hash,
        authorization: authorization.clone(),
    };
    projection.validate(alias)?;
    if alias.canonical_hash != record.canonical_hash
        || alias.actor_id != record.actor_id
        || alias.idempotency_key != record.idempotency_key
        || alias.original_target_id != record.original_scope.authority.target_id
    {
        return Err(ContractError::InvalidScope);
    }
    retry.validate(alias)?;
    if retry.payload_hash != alias.original_payload_hash {
        return Ok(DestinationAliasResolution::Conflict {
            original_alias_id: alias.alias_id.clone(),
        });
    }
    if record.terminal_result.is_some() || record.target_terminal_result.is_some() {
        Ok(DestinationAliasResolution::RetainedResult {
            original_alias_id: alias.alias_id.clone(),
            record: record.clone(),
        })
    } else {
        Ok(DestinationAliasResolution::OutcomeUnknown {
            original_alias_id: alias.alias_id.clone(),
            record: record.clone(),
        })
    }
}

// Every immutable identity component is explicit at this public authorization boundary.
#[allow(clippy::too_many_arguments)]
pub fn validate_transfer_alias(
    alias: &IdempotencyAlias,
    original_scope: &OriginalOperationScope,
    destination_target_id: &TargetId,
    destination_scope: &AuthorityScope,
    actor_id: &ActorId,
    key: &IdempotencyKey,
    original_payload_hash: CanonicalRequestHash,
    authorization: DestinationAliasAuthorization,
) -> Result<(), ContractError> {
    alias.validate(original_scope)?;
    destination_scope.validate()?;
    if destination_scope.target_id != *destination_target_id
        || destination_scope.target_lineage_id != alias.original_authority_scope.target_lineage_id
        || alias.actor_id != *actor_id
        || alias.idempotency_key != *key
    {
        return Err(ContractError::InvalidScope);
    }
    let projection = DestinationAliasProjection {
        original_alias_id: alias.alias_id.clone(),
        destination_authority_scope: destination_scope.clone(),
        destination_target_id: destination_target_id.clone(),
        original_payload_hash,
        authorization,
    };
    projection.validate(alias)
}

pub fn validate_transfer_pairing_context(
    source_pairing: &PairingId,
    destination_pairing: &PairingId,
    same_authenticated_transfer: bool,
) -> Result<(), ContractError> {
    if same_authenticated_transfer && source_pairing == destination_pairing {
        Ok(())
    } else {
        Err(ContractError::InvalidScope)
    }
}
