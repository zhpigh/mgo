//! Deterministic mock-only models for the WP1 transfer-remediation contract.
//! These fakes do not authenticate a real peer, perform transport, or implement
//! production cryptography; their hashes are stable test sentinels.
use crate::authority::{RemoteDesktopBridge, RemoteLease};
use crate::final_contract::MockAuthorityScope;
use crate::fixtures::standard_fixtures;
use crate::model::{DeliveryDisposition, Direction, ErrorCode, OperationResult, OperationState};
use std::collections::BTreeSet;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DestinationAlias {
    pub lineage: String,
    pub original_scope: String,
    pub original_target_id: String,
    pub actor_id: String,
    pub idempotency_key: String,
    pub original_canonical_hash: String,
    pub original_payload_hash: String,
    pub destination_scope: String,
    pub destination_target_id: String,
    pub destination_authorized: bool,
    pub result: OperationResult,
}

impl DestinationAlias {
    pub fn validate(&self) -> Result<(), ErrorCode> {
        if [
            self.lineage.as_str(),
            self.original_scope.as_str(),
            self.original_target_id.as_str(),
            self.actor_id.as_str(),
            self.idempotency_key.as_str(),
            self.original_canonical_hash.as_str(),
            self.original_payload_hash.as_str(),
            self.destination_scope.as_str(),
            self.destination_target_id.as_str(),
        ]
        .iter()
        .any(|value| value.is_empty())
            || !self.destination_authorized
        {
            return Err(ErrorCode::TransferIncomplete);
        }
        if self.original_target_id == self.destination_target_id
            || self.result.operation_id.is_empty()
        {
            return Err(ErrorCode::InvalidRequest);
        }
        Ok(())
    }

    /// Both immutable source anchors are checked. The destination canonical hash
    /// may differ because target scope changed; it never replaces the source hash.
    pub fn resolve(
        &self,
        canonical_hash: &str,
        payload_hash: &str,
    ) -> Result<&OperationResult, ErrorCode> {
        self.validate()?;
        if canonical_hash != self.original_canonical_hash
            || payload_hash != self.original_payload_hash
        {
            return Err(ErrorCode::IdempotencyConflict);
        }
        Ok(&self.result)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthenticatedTransfer {
    pub pairing_id: String,
    pub grant_pairing_id: String,
    pub source_peer: String,
    pub destination_peer: String,
    pub grant_source_peer: String,
    pub grant_destination_peer: String,
    pub orientation: String,
    pub grant_orientation: String,
    pub manifest_hash: String,
    pub expected_manifest_hash: String,
    pub record_hashes: Vec<String>,
    pub expected_record_hashes: BTreeSet<String>,
    pub expected_count: usize,
    pub authenticated_by: String,
    pub complete: bool,
}

impl AuthenticatedTransfer {
    pub fn validate(&self) -> Result<(), ErrorCode> {
        let mut seen = BTreeSet::new();
        if self.pairing_id.is_empty()
            || self.pairing_id != self.grant_pairing_id
            || self.source_peer.is_empty()
            || self.destination_peer.is_empty()
            || self.source_peer == self.destination_peer
            || self.source_peer != self.grant_source_peer
            || self.destination_peer != self.grant_destination_peer
            || !matches!(self.orientation.as_str(), "host_to_phone" | "phone_to_host")
            || self.orientation != self.grant_orientation
            || self.manifest_hash.is_empty()
            || self.manifest_hash != self.expected_manifest_hash
            || self.authenticated_by != self.source_peer
            || !self.complete
            || self.expected_count != self.record_hashes.len()
            || self
                .record_hashes
                .iter()
                .any(|hash| hash.is_empty() || !seen.insert(hash.clone()))
            || seen != self.expected_record_hashes
        {
            return Err(ErrorCode::TransferIncomplete);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActivationStatus {
    NotAuthorized,
    Committed,
    OutcomeUnknown,
    Aborted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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
}

impl TransferRecoveryAction {
    pub const ALL: [Self; 9] = [
        Self::ResumeSourceSeal,
        Self::ReconcileAndExport,
        Self::ResumeCompleteExport,
        Self::ResumeStagingSameManifest,
        Self::RetryAuthorizedActivation,
        Self::ResolveActivationCommit,
        Self::RevalidateDestinationBeforeReady,
        Self::DestinationAuthority,
        Self::ResumeSourceOnlyWithProofNoActivation,
    ];
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivationAuthorization {
    pub transfer_id: String,
    pub manifest_hash: String,
    pub source_epoch: u64,
    pub destination_epoch: u64,
    pub session_id: String,
    pub session_generation: u64,
    pub claim_id: String,
    pub claim_epoch: u64,
    pub fence_epoch: u64,
    pub generation_observed_at: u64,
    pub nonce: String,
    pub issued_at: u64,
    pub expires_at: u64,
    pub authorization_hash: String,
}

impl ActivationAuthorization {
    pub fn compute_hash(&self) -> String {
        mock_hash(&format!(
            "activation-authorization-v1|{}|{}|{}|{}|{}|{}|{}|{}|{}|{}|{}|{}|{}",
            self.transfer_id,
            self.manifest_hash,
            self.source_epoch,
            self.destination_epoch,
            self.session_id,
            self.session_generation,
            self.claim_id,
            self.claim_epoch,
            self.fence_epoch,
            self.generation_observed_at,
            self.nonce,
            self.issued_at,
            self.expires_at
        ))
    }

    pub fn validate_integrity(&self) -> Result<(), ErrorCode> {
        if self.transfer_id.is_empty()
            || self.manifest_hash.is_empty()
            || self.session_id.is_empty()
            || self.claim_id.is_empty()
            || self.nonce.is_empty()
            || self.source_epoch == 0
            || self.destination_epoch == 0
            || self.session_generation == 0
            || self.claim_epoch == 0
            || self.fence_epoch == 0
            || self.issued_at == 0
            || self.issued_at >= self.expires_at
            || self.generation_observed_at > self.issued_at
            || self.authorization_hash != self.compute_hash()
        {
            return Err(ErrorCode::InvalidRequest);
        }
        Ok(())
    }

    pub fn validate_for_authorization(
        &self,
        now: u64,
        source_sealed_at: u64,
        record_updated_at: u64,
        grant_expires_at: u64,
    ) -> Result<(), ErrorCode> {
        self.validate_integrity()?;
        if self.issued_at != now
            || self.issued_at < source_sealed_at
            || self.generation_observed_at < record_updated_at
            || self.issued_at >= grant_expires_at
        {
            return Err(ErrorCode::InvalidRequest);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivationReceipt {
    pub transfer_id: String,
    pub manifest_hash: String,
    pub destination_epoch: u64,
    pub session_id: String,
    pub session_generation: u64,
    pub claim_id: String,
    pub claim_epoch: u64,
    pub fence_epoch: u64,
    pub authorization_nonce: String,
    pub activated_at: u64,
    pub receipt_hash: String,
}

impl ActivationReceipt {
    pub fn compute_hash(&self) -> String {
        receipt_digest(self)
    }

    pub fn validate_integrity(&self) -> Result<(), ErrorCode> {
        if self.transfer_id.is_empty()
            || self.manifest_hash.is_empty()
            || self.session_id.is_empty()
            || self.claim_id.is_empty()
            || self.authorization_nonce.is_empty()
            || self.destination_epoch == 0
            || self.session_generation == 0
            || self.claim_epoch == 0
            || self.fence_epoch == 0
            || self.receipt_hash != receipt_digest(self)
        {
            return Err(ErrorCode::InvalidRequest);
        }
        Ok(())
    }

    pub fn validate_core(
        &self,
        authorization: &ActivationAuthorization,
        source_sealed_at: u64,
        record_updated_at: u64,
    ) -> Result<(), ErrorCode> {
        self.validate_integrity()?;
        if self.transfer_id != authorization.transfer_id
            || self.manifest_hash != authorization.manifest_hash
            || self.destination_epoch != authorization.destination_epoch
            || self.session_id != authorization.session_id
            || self.session_generation != authorization.session_generation
            || self.claim_id != authorization.claim_id
            || self.claim_epoch != authorization.claim_epoch
            || self.fence_epoch != authorization.fence_epoch
            || self.authorization_nonce != authorization.nonce
            || self.activated_at < authorization.issued_at
            || self.activated_at < source_sealed_at
            || self.activated_at >= authorization.expires_at
            || self.activated_at > record_updated_at
        {
            return Err(ErrorCode::InvalidRequest);
        }
        Ok(())
    }

    pub fn validate_peer(
        &self,
        authorization: &ActivationAuthorization,
        source_sealed_at: u64,
        current_generation: u64,
        observed_at: u64,
    ) -> Result<(), ErrorCode> {
        self.validate_core(authorization, source_sealed_at, observed_at)?;
        if self.session_generation != current_generation {
            return Err(ErrorCode::StaleSession);
        }
        Ok(())
    }

    pub fn validate_wire(
        &self,
        authorization: &ActivationAuthorization,
        observed_at: u64,
    ) -> Result<(), ErrorCode> {
        self.validate_core(authorization, authorization.issued_at, observed_at)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivationStatusReply {
    pub transfer_id: String,
    pub status: ActivationStatus,
    pub receipt: Option<ActivationReceipt>,
    pub recovery_action: TransferRecoveryAction,
}

impl ActivationStatusReply {
    pub fn validate(&self) -> Result<(), ErrorCode> {
        if self.transfer_id.is_empty() {
            return Err(ErrorCode::InvalidScope);
        }
        if let Some(receipt) = &self.receipt {
            receipt.validate_integrity()?;
            if receipt.transfer_id != self.transfer_id || self.status != ActivationStatus::Committed
            {
                return Err(ErrorCode::InvalidScope);
            }
        }
        let valid = match self.status {
            ActivationStatus::NotAuthorized => {
                self.receipt.is_none()
                    && matches!(
                        self.recovery_action,
                        TransferRecoveryAction::ResumeSourceSeal
                            | TransferRecoveryAction::ReconcileAndExport
                            | TransferRecoveryAction::ResumeCompleteExport
                            | TransferRecoveryAction::ResumeStagingSameManifest
                    )
            }
            ActivationStatus::OutcomeUnknown => {
                self.receipt.is_none()
                    && self.recovery_action == TransferRecoveryAction::ResolveActivationCommit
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
        if valid {
            Ok(())
        } else {
            Err(ErrorCode::InvalidScope)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActivationPhase {
    Staged,
    CommitAuthorized,
    Active,
    Aborted,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivationAbortProof {
    pub has_source_seal: bool,
    pub source_epoch: u64,
    pub session_generation: u64,
    pub claim_epoch: u64,
    pub fence_epoch: u64,
    pub aborted_at: u64,
    pub sealed_at: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivationCoordinator {
    pub authorization: Option<ActivationAuthorization>,
    pub receipt: Option<ActivationReceipt>,
    pub commit_count: u64,
    pub source_dispatch_count: u64,
    pub destination_dispatch_count: u64,
    pub expected_cleanup: BTreeSet<String>,
    pub actual_cleanup: BTreeSet<String>,
    pub manifest_frozen_reconciled: bool,
    pub phase: ActivationPhase,
    pub sealed_at: u64,
    pub updated_at: u64,
    pub abort_proof: Option<ActivationAbortProof>,
    pub acknowledged: bool,
}

impl ActivationCoordinator {
    pub fn new(expected_cleanup: BTreeSet<String>) -> Self {
        Self {
            authorization: None,
            receipt: None,
            commit_count: 0,
            source_dispatch_count: 0,
            destination_dispatch_count: 0,
            expected_cleanup,
            actual_cleanup: BTreeSet::new(),
            manifest_frozen_reconciled: false,
            phase: ActivationPhase::Staged,
            sealed_at: 0,
            updated_at: 0,
            abort_proof: None,
            acknowledged: false,
        }
    }

    pub fn status(&self) -> ActivationStatus {
        if self.receipt.is_some() {
            ActivationStatus::Committed
        } else if self.phase == ActivationPhase::Aborted {
            ActivationStatus::Aborted
        } else if self.phase == ActivationPhase::CommitAuthorized {
            ActivationStatus::OutcomeUnknown
        } else {
            ActivationStatus::NotAuthorized
        }
    }

    pub fn authorize(
        &mut self,
        authorization: ActivationAuthorization,
        now: u64,
        source_sealed_at: u64,
        record_updated_at: u64,
        grant_expires_at: u64,
    ) -> Result<(), ErrorCode> {
        authorization.validate_for_authorization(
            now,
            source_sealed_at,
            record_updated_at,
            grant_expires_at,
        )?;
        match &self.authorization {
            Some(existing) if existing == &authorization => return Ok(()),
            Some(_) => return Err(ErrorCode::IdempotencyConflict),
            None => {}
        }
        if self.receipt.is_some() || self.phase == ActivationPhase::Aborted {
            return Err(ErrorCode::InvalidRequest);
        }
        self.sealed_at = source_sealed_at;
        self.updated_at = now;
        self.authorization = Some(authorization);
        self.phase = ActivationPhase::CommitAuthorized;
        Ok(())
    }

    pub fn commit(
        &mut self,
        now: u64,
        lose_ack: bool,
        retry: Option<ActivationReceipt>,
    ) -> Result<ActivationReceipt, ErrorCode> {
        let authorization = self
            .authorization
            .clone()
            .ok_or(ErrorCode::TransferRejected)?;
        if let Some(existing) = &self.receipt {
            return match retry {
                Some(receipt) if receipt == *existing => {
                    receipt.validate_core(&authorization, self.sealed_at, receipt.activated_at)?;
                    Ok(existing.clone())
                }
                Some(_) => Err(ErrorCode::IdempotencyConflict),
                None => Err(ErrorCode::IdempotencyConflict),
            };
        }
        if self.phase != ActivationPhase::CommitAuthorized
            || now < authorization.issued_at
            || now < self.sealed_at
            || now >= authorization.expires_at
        {
            return Err(ErrorCode::TransferRejected);
        }
        let mut receipt = ActivationReceipt {
            transfer_id: authorization.transfer_id.clone(),
            manifest_hash: authorization.manifest_hash.clone(),
            destination_epoch: authorization.destination_epoch,
            session_id: authorization.session_id.clone(),
            session_generation: authorization.session_generation,
            claim_id: authorization.claim_id.clone(),
            claim_epoch: authorization.claim_epoch,
            fence_epoch: authorization.fence_epoch,
            authorization_nonce: authorization.nonce.clone(),
            activated_at: now,
            receipt_hash: String::new(),
        };
        receipt.receipt_hash = receipt.compute_hash();
        receipt.validate_core(&authorization, self.sealed_at, now)?;
        self.receipt = Some(receipt.clone());
        self.commit_count += 1;
        self.updated_at = now;
        self.phase = ActivationPhase::Active;
        self.acknowledged = !lose_ack;
        Ok(receipt)
    }

    pub fn resolve_commit(
        &mut self,
        current_generation: u64,
        observed_at: u64,
    ) -> Result<ActivationReceipt, ErrorCode> {
        let authorization = self
            .authorization
            .clone()
            .ok_or(ErrorCode::TransferIncomplete)?;
        let receipt = self.receipt.clone().ok_or(ErrorCode::TransferIncomplete)?;
        receipt.validate_peer(
            &authorization,
            self.sealed_at,
            current_generation,
            observed_at,
        )?;
        self.acknowledged = true;
        Ok(receipt)
    }

    pub fn mark_ready(
        &mut self,
        expected: &BTreeSet<String>,
        actual: &BTreeSet<String>,
        frozen_reconciled: bool,
        fresh_authority: bool,
    ) -> Result<(), ErrorCode> {
        if self.status() != ActivationStatus::Committed
            || !frozen_reconciled
            || !fresh_authority
            || expected != actual
        {
            return Err(ErrorCode::TransferIncomplete);
        }
        self.expected_cleanup = expected.clone();
        self.actual_cleanup = actual.clone();
        self.manifest_frozen_reconciled = true;
        Ok(())
    }

    pub fn abort(&mut self, proof: ActivationAbortProof) -> Result<(), ErrorCode> {
        if self.receipt.is_some() || self.phase == ActivationPhase::Active {
            return Err(ErrorCode::TransferRejected);
        }
        if self.abort_proof.as_ref() == Some(&proof) {
            return Ok(());
        }
        let authorization = self.authorization.clone();
        if !proof.has_source_seal
            || proof.source_epoch == 0
            || proof.session_generation == 0
            || proof.claim_epoch == 0
            || proof.fence_epoch == 0
            || proof.aborted_at < proof.sealed_at
            || authorization.as_ref().is_some_and(|auth| {
                proof.source_epoch <= auth.source_epoch
                    || proof.session_generation <= auth.session_generation
                    || proof.claim_epoch <= auth.claim_epoch
                    || proof.fence_epoch <= auth.fence_epoch
            })
        {
            return Err(ErrorCode::TransferRejected);
        }
        self.abort_proof = Some(proof);
        self.phase = ActivationPhase::Aborted;
        Ok(())
    }
}

fn receipt_digest(receipt: &ActivationReceipt) -> String {
    mock_hash(&format!(
        "{}|{}|{}|{}|{}|{}|{}|{}|{}|{}",
        receipt.transfer_id,
        receipt.manifest_hash,
        receipt.destination_epoch,
        receipt.session_id,
        receipt.session_generation,
        receipt.claim_id,
        receipt.claim_epoch,
        receipt.fence_epoch,
        receipt.authorization_nonce,
        receipt.activated_at
    ))
}

fn mock_hash(value: &str) -> String {
    let mut hash = 0xcbf29ce484222325_u64;
    for byte in value.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("mock-fnv1a64-{hash:016x}")
}

/// Target- and authority-scoped peer-session acceptance; caller-supplied target
/// identity alone cannot override the attested session authority.
pub fn peer_session_matches(
    expected_target: &str,
    expected_authority: &str,
    target: &str,
    authority: &str,
    expected_generation: u64,
    generation: u64,
    owner: &str,
) -> bool {
    !expected_target.is_empty()
        && expected_target == target
        && !expected_authority.is_empty()
        && expected_authority == authority
        && expected_generation != 0
        && expected_generation == generation
        && owner == "wp4b"
}

/// Canonical four-way audit identity is represented by distinct values.
pub fn four_way_audit_is_distinct(
    human: &str,
    confirmation: &str,
    principal: &str,
    phone_app: &str,
    paired_computer: &str,
) -> bool {
    let values = [human, confirmation, principal, phone_app, paired_computer];
    values.iter().all(|value| !value.is_empty())
        && values.iter().collect::<BTreeSet<_>>().len() == values.len()
}

/// Retry/effect anchor check remains independent of delivery-row classification.
pub fn completed_effect_anchor(result: &OperationResult) -> bool {
    result.state == OperationState::Completed
        && result.outcome == crate::model::OperationOutcome::Completed
        && result.was_dispatched == crate::model::WasDispatched::True
}

pub fn retained_unknown(result: &OperationResult) -> bool {
    result.state == OperationState::OutcomeUnknown
        && result.delivery_disposition == DeliveryDisposition::Unknown
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteLeaseRenewalRequest {
    pub lease: RemoteLease,
    pub observed_at: u64,
    pub requested_ttl_ms: u64,
}

impl RemoteLeaseRenewalRequest {
    pub fn validate(&self) -> Result<u64, ErrorCode> {
        self.lease.validate()?;
        if self.requested_ttl_ms == 0
            || self.observed_at < self.lease.issued_at
            || self.observed_at >= self.lease.expires_at
        {
            return Err(ErrorCode::InvalidRequest);
        }
        let new_expiry = self
            .observed_at
            .checked_add(self.requested_ttl_ms)
            .ok_or(ErrorCode::InvalidRequest)?;
        if new_expiry <= self.lease.expires_at {
            return Err(ErrorCode::InvalidRequest);
        }
        Ok(new_expiry)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetFencePolicy {
    Normal,
    EmergencyOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetFenceAction {
    Normal,
    Emergency,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetFenceSession {
    pub authority_scope: MockAuthorityScope,
    pub target_session_id: String,
    pub target_session_generation: u64,
    pub policy: TargetFencePolicy,
    pub capabilities: BTreeSet<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetFenceRequest {
    pub authority_scope: MockAuthorityScope,
    pub target_session_id: String,
    pub target_session_generation: u64,
    pub current_fence_epoch: u64,
    pub next_fence_epoch: u64,
    pub action: TargetFenceAction,
}

impl TargetFenceSession {
    pub fn validate_fence(&self, request: &TargetFenceRequest) -> Result<(), ErrorCode> {
        self.authority_scope.validate()?;
        if request.authority_scope != self.authority_scope
            || request.target_session_id != self.target_session_id
        {
            return Err(ErrorCode::PermissionDenied);
        }
        if request.target_session_generation != self.target_session_generation {
            return Err(ErrorCode::StaleSession);
        }
        if request.next_fence_epoch <= request.current_fence_epoch {
            return Err(ErrorCode::StaleFence);
        }
        if request.action == TargetFenceAction::Emergency {
            if self.policy != TargetFencePolicy::EmergencyOnly {
                return Err(ErrorCode::PermissionDenied);
            }
            if !self.capabilities.contains("emergency_fence") {
                return Err(ErrorCode::UnsupportedCapability);
            }
        }
        Ok(())
    }
}

fn authorization() -> ActivationAuthorization {
    let mut authorization = ActivationAuthorization {
        transfer_id: "transfer-a".into(),
        manifest_hash: "manifest-a".into(),
        source_epoch: 4,
        destination_epoch: 5,
        session_id: "session-destination".into(),
        session_generation: 3,
        claim_id: "claim-destination".into(),
        claim_epoch: 2,
        fence_epoch: 8,
        generation_observed_at: 20,
        nonce: "nonce-a".into(),
        issued_at: 20,
        expires_at: 100,
        authorization_hash: String::new(),
    };
    authorization.authorization_hash = authorization.compute_hash();
    authorization
}

fn rehash(authorization: &mut ActivationAuthorization) {
    authorization.authorization_hash = authorization.compute_hash();
}

fn receipt(authorization: &ActivationAuthorization, activated_at: u64) -> ActivationReceipt {
    let mut receipt = ActivationReceipt {
        transfer_id: authorization.transfer_id.clone(),
        manifest_hash: authorization.manifest_hash.clone(),
        destination_epoch: authorization.destination_epoch,
        session_id: authorization.session_id.clone(),
        session_generation: authorization.session_generation,
        claim_id: authorization.claim_id.clone(),
        claim_epoch: authorization.claim_epoch,
        fence_epoch: authorization.fence_epoch,
        authorization_nonce: authorization.nonce.clone(),
        activated_at,
        receipt_hash: String::new(),
    };
    receipt.receipt_hash = receipt.compute_hash();
    receipt
}

fn coordinator() -> ActivationCoordinator {
    let mut coordinator = ActivationCoordinator::new(BTreeSet::from(["held-input".into()]));
    coordinator
        .authorize(authorization(), 20, 18, 20, 200)
        .unwrap();
    coordinator
}

fn lease_fixture() -> RemoteLease {
    let fixture = standard_fixtures()
        .into_iter()
        .find(|fixture| fixture.direction == Direction::ConnectedComputer)
        .unwrap();
    let mut lease = RemoteDesktopBridge::new(fixture).unwrap().lease;
    lease.issued_at = 10;
    lease.expires_at = 100;
    lease
}

fn target_fence_fixture() -> (TargetFenceSession, TargetFenceRequest) {
    let lease = lease_fixture();
    let session = TargetFenceSession {
        authority_scope: lease.authority_scope,
        target_session_id: lease.target_session_id,
        target_session_generation: lease.target_session_generation,
        policy: TargetFencePolicy::Normal,
        capabilities: BTreeSet::new(),
    };
    let request = TargetFenceRequest {
        authority_scope: session.authority_scope.clone(),
        target_session_id: session.target_session_id.clone(),
        target_session_generation: session.target_session_generation,
        current_fence_epoch: lease.fence_epoch,
        next_fence_epoch: lease.fence_epoch + 1,
        action: TargetFenceAction::Normal,
    };
    (session, request)
}

pub fn activation_status_checks() -> Vec<(String, bool)> {
    let authorization = authorization();
    let receipt = receipt(&authorization, 25);
    let statuses = [
        ActivationStatus::NotAuthorized,
        ActivationStatus::OutcomeUnknown,
        ActivationStatus::Committed,
        ActivationStatus::Aborted,
    ];
    let status_names = ["not_authorized", "outcome_unknown", "committed", "aborted"];
    let action_names = [
        "resume_source_seal",
        "reconcile_and_export",
        "resume_complete_export",
        "resume_staging_same_manifest",
        "retry_authorized_activation",
        "resolve_activation_commit",
        "revalidate_destination_before_ready",
        "destination_authority",
        "resume_source_only_with_proof_no_activation",
    ];
    let mut checks: Vec<(String, bool)> = Vec::with_capacity(72);
    for (status, status_name) in statuses.into_iter().zip(status_names) {
        for (action, action_name) in TransferRecoveryAction::ALL.into_iter().zip(action_names) {
            for present in [false, true] {
                let reply = ActivationStatusReply {
                    transfer_id: authorization.transfer_id.clone(),
                    status,
                    receipt: present.then(|| receipt.clone()),
                    recovery_action: action,
                };
                let expected = match status {
                    ActivationStatus::NotAuthorized => {
                        !present
                            && matches!(
                                action,
                                TransferRecoveryAction::ResumeSourceSeal
                                    | TransferRecoveryAction::ReconcileAndExport
                                    | TransferRecoveryAction::ResumeCompleteExport
                                    | TransferRecoveryAction::ResumeStagingSameManifest
                            )
                    }
                    ActivationStatus::OutcomeUnknown => {
                        !present && action == TransferRecoveryAction::ResolveActivationCommit
                    }
                    ActivationStatus::Committed => {
                        present
                            && matches!(
                                action,
                                TransferRecoveryAction::RevalidateDestinationBeforeReady
                                    | TransferRecoveryAction::DestinationAuthority
                            )
                    }
                    ActivationStatus::Aborted => {
                        !present
                            && action
                                == TransferRecoveryAction::ResumeSourceOnlyWithProofNoActivation
                    }
                };
                checks.push((
                    format!(
                        "activation_status_table.{status_name}.{action_name}.receipt_{present}"
                    ),
                    expected == reply.validate().is_ok(),
                ));
            }
        }
    }
    checks
}

pub fn second_remediation_checks() -> Vec<(&'static str, bool)> {
    let mut checks = Vec::with_capacity(21);
    let mut valid_authorization = authorization();
    checks.push((
        "activation_authorization_issued_at_required",
        valid_authorization
            .validate_for_authorization(20, 18, 20, 200)
            .is_ok()
            && {
                valid_authorization.issued_at = 0;
                rehash(&mut valid_authorization);
                valid_authorization.validate_integrity().is_err()
            },
    ));
    let mut before_seal = authorization();
    before_seal.issued_at = 17;
    rehash(&mut before_seal);
    checks.push((
        "activation_authorization_must_predate_source_seal",
        before_seal
            .validate_for_authorization(17, 18, 17, 200)
            .is_err(),
    ));
    checks.push((
        "activation_authorization_must_not_expire_before_manifest",
        authorization()
            .validate_for_authorization(20, 18, 20, 20)
            .is_err(),
    ));
    let mut stale_epoch = authorization();
    stale_epoch.generation_observed_at = 19;
    rehash(&mut stale_epoch);
    checks.push((
        "activation_authorization_must_postdate_source_epoch",
        stale_epoch
            .validate_for_authorization(20, 18, 21, 200)
            .is_err(),
    ));
    let mut idempotent = ActivationCoordinator::new(BTreeSet::new());
    let same = authorization();
    checks.push((
        "activation_authorization_unchanged_idempotent",
        idempotent.authorize(same.clone(), 20, 18, 20, 200).is_ok()
            && idempotent.authorize(same, 20, 18, 20, 200).is_ok()
            && {
                let mut changed = authorization();
                changed.nonce = "nonce-b".into();
                rehash(&mut changed);
                idempotent.authorize(changed, 20, 18, 20, 200).is_err()
            },
    ));
    let auth = authorization();
    checks.push((
        "activation_receipt_core_rejects_predating_authorization",
        receipt(&auth, 19).validate_core(&auth, 18, 25).is_err(),
    ));
    checks.push((
        "activation_receipt_peer_rejects_stale_destination_generation",
        receipt(&auth, 25)
            .validate_peer(&auth, 18, auth.session_generation + 1, 25)
            .is_err(),
    ));
    checks.push((
        "activation_receipt_wire_rejects_predating_authorization",
        receipt(&auth, 19).validate_wire(&auth, 25).is_err(),
    ));
    let mut lost_ack = coordinator();
    let committed = lost_ack.commit(25, true, None).unwrap();
    let counters = (
        lost_ack.commit_count,
        lost_ack.source_dispatch_count,
        lost_ack.destination_dispatch_count,
    );
    checks.push((
        "activation_lost_ack_retry_exact_no_second_commit",
        lost_ack.commit(26, true, Some(committed)).is_ok()
            && counters
                == (
                    lost_ack.commit_count,
                    lost_ack.source_dispatch_count,
                    lost_ack.destination_dispatch_count,
                )
            && counters == (1, 0, 0),
    ));
    let mut conflict = coordinator();
    conflict.commit(25, true, None).unwrap();
    let changed = receipt(&authorization(), 26);
    checks.push((
        "activation_lost_ack_changed_retry_conflict",
        conflict.commit(26, true, Some(changed)).is_err() && conflict.commit_count == 1,
    ));
    let mut status = ActivationCoordinator::new(BTreeSet::new());
    status.authorize(authorization(), 20, 18, 20, 200).unwrap();
    checks.push((
        "activation_status_derived_from_durable_receipt",
        status.status() == ActivationStatus::OutcomeUnknown
            && status.commit(25, true, None).is_ok()
            && status.status() == ActivationStatus::Committed
            && status.resolve_commit(3, 26).is_ok()
            && status.commit_count == 1,
    ));
    let lease = lease_fixture();
    checks.push((
        "lease_renewal_rejects_observation_before_issuance",
        RemoteLeaseRenewalRequest {
            lease: lease.clone(),
            observed_at: 9,
            requested_ttl_ms: 100,
        }
        .validate()
        .is_err(),
    ));
    checks.push((
        "lease_renewal_accepts_observation_at_issuance",
        RemoteLeaseRenewalRequest {
            lease: lease.clone(),
            observed_at: 10,
            requested_ttl_ms: 100,
        }
        .validate()
            == Ok(110),
    ));
    checks.push((
        "lease_renewal_extends_prior_expiry",
        RemoteLeaseRenewalRequest {
            lease: lease.clone(),
            observed_at: 50,
            requested_ttl_ms: 80,
        }
        .validate()
            == Ok(130),
    ));
    checks.push((
        "lease_renewal_rejects_observation_at_or_after_expiry",
        RemoteLeaseRenewalRequest {
            lease,
            observed_at: 100,
            requested_ttl_ms: 80,
        }
        .validate()
        .is_err(),
    ));
    let (normal_session, normal_request) = target_fence_fixture();
    checks.push((
        "target_fence_normal_does_not_require_emergency_policy_or_capability",
        normal_session.validate_fence(&normal_request).is_ok(),
    ));
    let mut emergency_request = normal_request.clone();
    emergency_request.action = TargetFenceAction::Emergency;
    checks.push((
        "target_fence_emergency_rejects_normal_policy",
        normal_session.validate_fence(&emergency_request).is_err(),
    ));
    let mut emergency_session = normal_session.clone();
    emergency_session.policy = TargetFencePolicy::EmergencyOnly;
    checks.push((
        "target_fence_emergency_rejects_missing_capability",
        emergency_session
            .validate_fence(&emergency_request)
            .is_err(),
    ));
    emergency_session
        .capabilities
        .insert("emergency_fence".into());
    checks.push((
        "target_fence_emergency_accepts_policy_and_capability",
        emergency_session.validate_fence(&emergency_request).is_ok(),
    ));
    let mut wrong_scope = normal_request.clone();
    wrong_scope.authority_scope.target_id = "target:other".into();
    checks.push((
        "target_fence_rejects_wrong_authority_scope",
        normal_session.validate_fence(&wrong_scope).is_err(),
    ));
    let mut stale_session = normal_request;
    stale_session.target_session_generation += 1;
    checks.push((
        "target_fence_rejects_stale_target_session_generation",
        normal_session.validate_fence(&stale_session).is_err(),
    ));
    checks
}
