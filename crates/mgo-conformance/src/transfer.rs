use crate::model::{
    DeliveryDisposition, EffectConfirmation, ErrorCode, OperationOutcome, OperationResult,
    OperationState, WasDispatched,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthorityOwner {
    HostClaimAuthority,
    PhoneResidentAuthority,
}

impl AuthorityOwner {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::HostClaimAuthority => "host_claim_authority",
            Self::PhoneResidentAuthority => "phone_resident_authority",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferDirection {
    HostToPhone,
    PhoneToHost,
}

impl TransferDirection {
    pub const fn source(self) -> AuthorityOwner {
        match self {
            Self::HostToPhone => AuthorityOwner::HostClaimAuthority,
            Self::PhoneToHost => AuthorityOwner::PhoneResidentAuthority,
        }
    }

    pub const fn destination(self) -> AuthorityOwner {
        match self {
            Self::HostToPhone => AuthorityOwner::PhoneResidentAuthority,
            Self::PhoneToHost => AuthorityOwner::HostClaimAuthority,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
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
#[serde(rename_all = "snake_case")]
pub enum TransferBoundary {
    BeforeRequest,
    AfterRequest,
    AfterSourceSealed,
    AfterReconciled,
    AfterExported,
    AfterStaged,
    AfterCommitAuthorized,
    BeforeActivation,
    AfterActivationBeforeAck,
    AfterAckBeforeReady,
    AfterReadyBeforeCompleted,
}

impl TransferBoundary {
    pub const ALL: [Self; 11] = [
        Self::BeforeRequest,
        Self::AfterRequest,
        Self::AfterSourceSealed,
        Self::AfterReconciled,
        Self::AfterExported,
        Self::AfterStaged,
        Self::AfterCommitAuthorized,
        Self::BeforeActivation,
        Self::AfterActivationBeforeAck,
        Self::AfterAckBeforeReady,
        Self::AfterReadyBeforeCompleted,
    ];

    pub const fn phase(self) -> Option<TransferPhase> {
        match self {
            Self::BeforeRequest => None,
            Self::AfterRequest => Some(TransferPhase::Requested),
            Self::AfterSourceSealed => Some(TransferPhase::SourceSealed),
            Self::AfterReconciled => Some(TransferPhase::Reconciled),
            Self::AfterExported | Self::BeforeActivation => Some(TransferPhase::Exported),
            Self::AfterStaged => Some(TransferPhase::Staged),
            Self::AfterCommitAuthorized => Some(TransferPhase::CommitAuthorized),
            Self::AfterActivationBeforeAck | Self::AfterAckBeforeReady => {
                Some(TransferPhase::Active)
            }
            Self::AfterReadyBeforeCompleted => Some(TransferPhase::Ready),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransferRecord {
    pub operation_lineage_id: String,
    pub idempotency_alias: String,
    pub canonical_hash: String,
    pub operation_id: String,
    pub dispatch_intent: String,
    pub result: Option<OperationResult>,
    pub record_hash: String,
}

impl TransferRecord {
    pub fn new_in_progress(
        operation_lineage_id: &str,
        idempotency_alias: &str,
        canonical_hash: &str,
        operation_id: &str,
        dispatch_intent: &str,
    ) -> Self {
        let mut record = Self {
            operation_lineage_id: operation_lineage_id.to_string(),
            idempotency_alias: idempotency_alias.to_string(),
            canonical_hash: canonical_hash.to_string(),
            operation_id: operation_id.to_string(),
            dispatch_intent: dispatch_intent.to_string(),
            result: None,
            record_hash: String::new(),
        };
        record.refresh_hash();
        record
    }

    pub fn set_result(&mut self, result: OperationResult) -> Result<(), TransferError> {
        if result.operation_id != self.operation_id {
            return Err(TransferError::TransferIncomplete);
        }
        self.result = Some(result);
        self.refresh_hash();
        Ok(())
    }

    fn refresh_hash(&mut self) {
        let result =
            serde_json::to_string(&self.result).unwrap_or_else(|_| "unserializable".into());
        self.record_hash = mock_digest(&format!(
            "{}|{}|{}|{}|{}|{}",
            self.operation_lineage_id,
            self.idempotency_alias,
            self.canonical_hash,
            self.operation_id,
            self.dispatch_intent,
            result,
        ));
    }

    pub fn validate(&self) -> Result<(), TransferError> {
        if self.operation_lineage_id.is_empty()
            || self.idempotency_alias.is_empty()
            || self.canonical_hash.is_empty()
            || self.operation_id.is_empty()
            || self.dispatch_intent.is_empty()
            || self.record_hash.is_empty()
        {
            return Err(TransferError::TransferIncomplete);
        }
        let result =
            serde_json::to_string(&self.result).map_err(|_| TransferError::IntegrityFailure)?;
        let expected_hash = mock_digest(&format!(
            "{}|{}|{}|{}|{}|{}",
            self.operation_lineage_id,
            self.idempotency_alias,
            self.canonical_hash,
            self.operation_id,
            self.dispatch_intent,
            result,
        ));
        if self.record_hash != expected_hash {
            return Err(TransferError::IntegrityFailure);
        }
        if let Some(result) = &self.result {
            if result.operation_id != self.operation_id || !result.historical_valid() {
                return Err(TransferError::TransferIncomplete);
            }
            if result.state == OperationState::OutcomeUnknown
                && (result.outcome != OperationOutcome::Unknown
                    || result.effect_confirmation != EffectConfirmation::Unknown
                    || result.delivery_disposition != DeliveryDisposition::Unknown)
            {
                return Err(TransferError::TransferIncomplete);
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransferManifest {
    pub schema: String,
    pub target_lineage_id: String,
    pub source_target_id: String,
    pub destination_target_id: String,
    pub transfer_id: String,
    pub source_owner: AuthorityOwner,
    pub destination_owner: AuthorityOwner,
    pub record_count: usize,
    pub records_hash: String,
    pub manifest_hash: String,
    pub authenticated: bool,
    pub encrypted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransferBundle {
    pub manifest: TransferManifest,
    pub records: Vec<TransferRecord>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportFault {
    None,
    Truncated,
    Corrupt,
    Unauthenticated,
    MissingRecord,
    DuplicateRecord,
    StaleLineage,
    SchemaMismatch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferError {
    TransferIncomplete,
    TransferRejected,
    InvalidPhase,
    WrongOwner,
    AuthorityTransferred,
    IntegrityFailure,
    ReconciliationRequired,
    FreshAuthorityRequired,
    AliasConflict,
    ActivationAlreadyCommitted,
}

impl From<TransferError> for ErrorCode {
    fn from(error: TransferError) -> Self {
        match error {
            TransferError::TransferIncomplete => ErrorCode::TransferIncomplete,
            TransferError::TransferRejected => ErrorCode::TransferRejected,
            TransferError::InvalidPhase => ErrorCode::InvalidRequest,
            TransferError::WrongOwner => ErrorCode::PermissionDenied,
            TransferError::AuthorityTransferred => ErrorCode::AuthorityTransferred,
            TransferError::IntegrityFailure => ErrorCode::LedgerCorrupt,
            TransferError::ReconciliationRequired => ErrorCode::OwnershipUncertain,
            TransferError::FreshAuthorityRequired => ErrorCode::StaleClaim,
            TransferError::AliasConflict => ErrorCode::IdempotencyConflict,
            TransferError::ActivationAlreadyCommitted => ErrorCode::TransferIncomplete,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActivationReceipt {
    pub transfer_id: String,
    pub target_lineage_id: String,
    pub source_target_id: String,
    pub destination_target_id: String,
    pub destination_epoch: u64,
    pub commit_sequence: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorityTransfer {
    pub direction: TransferDirection,
    pub phase: TransferPhase,
    pub transfer_id: String,
    pub target_lineage_id: String,
    pub source_target_id: String,
    pub destination_target_id: String,
    pub source_epoch: u64,
    pub destination_epoch: u64,
    pub current_owner: AuthorityOwner,
    pub source_sealed: bool,
    pub reconciliation_complete: bool,
    pub bundle_exported: bool,
    pub destination_staged: bool,
    pub commit_authorized: bool,
    pub activation_committed: bool,
    pub activation_acknowledged: bool,
    pub activation_commit_count: u64,
    pub activation_receipt: Option<ActivationReceipt>,
    pub transfer_incomplete: bool,
    pub fresh_destination_authority: bool,
    pub source_dispatch_count: u64,
    pub destination_dispatch_count: u64,
    pub records: BTreeMap<String, TransferRecord>,
}

impl AuthorityTransfer {
    pub fn new(
        direction: TransferDirection,
        transfer_id: &str,
        target_lineage_id: &str,
        records: Vec<TransferRecord>,
    ) -> Result<Self, TransferError> {
        let source_target_id = format!("target:{}:source", direction.source().as_str());
        let destination_target_id =
            format!("target:{}:destination", direction.destination().as_str());
        Self::new_with_targets(
            direction,
            transfer_id,
            target_lineage_id,
            &source_target_id,
            &destination_target_id,
            records,
        )
    }

    pub fn new_with_targets(
        direction: TransferDirection,
        transfer_id: &str,
        target_lineage_id: &str,
        source_target_id: &str,
        destination_target_id: &str,
        records: Vec<TransferRecord>,
    ) -> Result<Self, TransferError> {
        if transfer_id.is_empty()
            || target_lineage_id.is_empty()
            || source_target_id.is_empty()
            || destination_target_id.is_empty()
            || source_target_id == destination_target_id
        {
            return Err(TransferError::TransferIncomplete);
        }
        let mut indexed = BTreeMap::new();
        for record in records {
            record.validate()?;
            if indexed
                .insert(record.idempotency_alias.clone(), record)
                .is_some()
            {
                return Err(TransferError::AliasConflict);
            }
        }
        Ok(Self {
            direction,
            phase: TransferPhase::Requested,
            transfer_id: transfer_id.to_string(),
            target_lineage_id: target_lineage_id.to_string(),
            source_target_id: source_target_id.to_string(),
            destination_target_id: destination_target_id.to_string(),
            source_epoch: 1,
            destination_epoch: 0,
            current_owner: direction.source(),
            source_sealed: false,
            reconciliation_complete: false,
            bundle_exported: false,
            destination_staged: false,
            commit_authorized: false,
            activation_committed: false,
            activation_acknowledged: false,
            activation_commit_count: 0,
            activation_receipt: None,
            transfer_incomplete: false,
            fresh_destination_authority: false,
            source_dispatch_count: 0,
            destination_dispatch_count: 0,
            records: indexed,
        })
    }

    pub fn seal_source(&mut self, caller: AuthorityOwner) -> Result<(), TransferError> {
        self.require_phase(TransferPhase::Requested)?;
        self.require_source(caller)?;
        self.source_sealed = true;
        self.phase = TransferPhase::SourceSealed;
        Ok(())
    }

    pub fn reconcile(&mut self, caller: AuthorityOwner) -> Result<(), TransferError> {
        self.require_phase(TransferPhase::SourceSealed)?;
        self.require_source(caller)?;
        self.reconciliation_complete = true;
        self.phase = TransferPhase::Reconciled;
        Ok(())
    }

    pub fn export(&mut self, caller: AuthorityOwner) -> Result<TransferBundle, TransferError> {
        self.require_phase(TransferPhase::Reconciled)?;
        self.require_source(caller)?;
        if !self.reconciliation_complete {
            return Err(TransferError::ReconciliationRequired);
        }
        self.bundle_exported = true;
        self.phase = TransferPhase::Exported;
        Ok(self.make_bundle())
    }

    pub fn stage(
        &mut self,
        caller: AuthorityOwner,
        bundle: &TransferBundle,
        fault: ImportFault,
    ) -> Result<(), TransferError> {
        self.require_phase(TransferPhase::Exported)?;
        if caller != self.direction.destination() {
            return Err(TransferError::WrongOwner);
        }
        validate_bundle(
            bundle,
            &self.target_lineage_id,
            &self.source_target_id,
            &self.destination_target_id,
            self.transfer_id.as_str(),
            fault,
        )?;
        if bundle.manifest.source_owner != self.direction.source()
            || bundle.manifest.destination_owner != self.direction.destination()
        {
            return Err(TransferError::WrongOwner);
        }
        self.destination_staged = true;
        self.phase = TransferPhase::Staged;
        Ok(())
    }

    pub fn authorize_commit(&mut self, caller: AuthorityOwner) -> Result<(), TransferError> {
        self.require_phase(TransferPhase::Staged)?;
        self.require_source(caller)?;
        if !self.destination_staged || !self.reconciliation_complete {
            return Err(TransferError::TransferIncomplete);
        }
        self.commit_authorized = true;
        self.phase = TransferPhase::CommitAuthorized;
        Ok(())
    }

    /// The destination becomes authoritative exactly once. A lost acknowledgment
    /// leaves the transfer active and retained-key-only; source dispatch is never
    /// revived by retrying the acknowledgment.
    pub fn activate(
        &mut self,
        caller: AuthorityOwner,
        lose_ack: bool,
    ) -> Result<(), TransferError> {
        self.require_phase(TransferPhase::CommitAuthorized)?;
        if caller != self.direction.destination() {
            return Err(TransferError::WrongOwner);
        }
        if !self.commit_authorized || !self.destination_staged {
            return Err(TransferError::TransferIncomplete);
        }
        let destination_epoch = self
            .source_epoch
            .checked_add(1)
            .ok_or(TransferError::TransferIncomplete)?;
        let commit_sequence = self
            .activation_commit_count
            .checked_add(1)
            .ok_or(TransferError::TransferIncomplete)?;
        self.activation_committed = true;
        self.current_owner = self.direction.destination();
        self.destination_epoch = destination_epoch;
        self.phase = TransferPhase::Active;
        self.activation_acknowledged = !lose_ack;
        self.activation_commit_count = commit_sequence;
        self.activation_receipt = Some(ActivationReceipt {
            transfer_id: self.transfer_id.clone(),
            target_lineage_id: self.target_lineage_id.clone(),
            source_target_id: self.source_target_id.clone(),
            destination_target_id: self.destination_target_id.clone(),
            destination_epoch,
            commit_sequence,
        });
        Ok(())
    }

    pub fn acknowledge_activation(&mut self, caller: AuthorityOwner) -> Result<(), TransferError> {
        self.resolve_lost_activation_ack(caller)?;
        Ok(())
    }

    /// Resolve a lost acknowledgment from the durable receipt. This method only
    /// acknowledges the existing commit; it never commits or dispatches again.
    pub fn resolve_lost_activation_ack(
        &mut self,
        caller: AuthorityOwner,
    ) -> Result<ActivationReceipt, TransferError> {
        if self.phase != TransferPhase::Active || !self.activation_committed {
            return Err(TransferError::InvalidPhase);
        }
        if caller != self.direction.destination() {
            return Err(TransferError::WrongOwner);
        }
        let receipt = self
            .activation_receipt
            .clone()
            .ok_or(TransferError::TransferIncomplete)?;
        self.activation_acknowledged = true;
        Ok(receipt)
    }

    pub fn mark_ready(
        &mut self,
        caller: AuthorityOwner,
        fresh_claim_session_fence: bool,
    ) -> Result<(), TransferError> {
        self.require_phase(TransferPhase::Active)?;
        if caller != self.direction.destination() {
            return Err(TransferError::WrongOwner);
        }
        if !self.activation_committed || !self.activation_acknowledged {
            return Err(TransferError::TransferIncomplete);
        }
        if !fresh_claim_session_fence {
            return Err(TransferError::FreshAuthorityRequired);
        }
        self.fresh_destination_authority = true;
        self.phase = TransferPhase::Ready;
        Ok(())
    }

    pub fn complete(&mut self, caller: AuthorityOwner) -> Result<(), TransferError> {
        self.require_phase(TransferPhase::Ready)?;
        if caller != self.direction.destination() {
            return Err(TransferError::WrongOwner);
        }
        self.phase = TransferPhase::Completed;
        Ok(())
    }

    pub fn abort(
        &mut self,
        caller: AuthorityOwner,
        durable_proof_no_activation: bool,
        reconciled: bool,
    ) -> Result<(), TransferError> {
        self.require_source(caller)?;
        if self.activation_committed || !durable_proof_no_activation || !reconciled {
            return Err(TransferError::ActivationAlreadyCommitted);
        }
        let source_epoch = self
            .source_epoch
            .checked_add(1)
            .ok_or(TransferError::TransferIncomplete)?;
        self.source_epoch = source_epoch;
        self.current_owner = self.direction.source();
        self.phase = TransferPhase::Aborted;
        self.reconciliation_complete = true;
        self.source_sealed = false;
        Ok(())
    }

    pub fn may_dispatch(
        &self,
        caller: AuthorityOwner,
        is_retained_key: bool,
        fresh_claim_session_fence: bool,
    ) -> bool {
        if is_retained_key {
            return false;
        }
        if self.transfer_incomplete {
            return false;
        }
        match self.phase {
            TransferPhase::Requested => {
                caller == self.direction.source() && fresh_claim_session_fence
            }
            TransferPhase::Ready | TransferPhase::Completed => {
                caller == self.direction.destination()
                    && self.fresh_destination_authority
                    && fresh_claim_session_fence
            }
            TransferPhase::SourceSealed
            | TransferPhase::Reconciled
            | TransferPhase::Exported
            | TransferPhase::Staged
            | TransferPhase::CommitAuthorized
            | TransferPhase::Active
            | TransferPhase::Aborted => false,
        }
    }

    pub fn lookup_retained(&self, alias: &str) -> Result<Option<&TransferRecord>, TransferError> {
        match self.records.get(alias) {
            Some(record) => {
                record.validate()?;
                Ok(Some(record))
            }
            None => Ok(None),
        }
    }

    /// Same-key reuse returns the original result even after a restart. A
    /// different canonical payload is a conflict and never dispatches.
    pub fn submit_retained(
        &self,
        alias: &str,
        canonical_hash: &str,
    ) -> Result<Option<&OperationResult>, TransferError> {
        let record = self
            .records
            .get(alias)
            .ok_or(TransferError::TransferIncomplete)?;
        record.validate()?;
        if record.canonical_hash != canonical_hash {
            return Err(TransferError::AliasConflict);
        }
        Ok(record.result.as_ref())
    }

    /// Record the exact durable alias and canonical payload before dispatch.
    /// The record is retained even if the process crashes immediately after
    /// the backend effect, so the same key can never silently dispatch twice.
    pub fn record_dispatch(
        &mut self,
        caller: AuthorityOwner,
        record: TransferRecord,
    ) -> Result<(), TransferError> {
        if caller == self.direction.source()
            && matches!(
                self.phase,
                TransferPhase::Active | TransferPhase::Ready | TransferPhase::Completed
            )
        {
            return Err(TransferError::AuthorityTransferred);
        }
        if !self.may_dispatch(caller, false, true) {
            return Err(TransferError::TransferIncomplete);
        }
        if record.result.is_some() {
            return Err(TransferError::TransferIncomplete);
        }
        record.validate()?;
        if self.records.contains_key(&record.idempotency_alias) {
            return Err(TransferError::AliasConflict);
        }
        let is_source = caller == self.direction.source();
        let next_count = if is_source {
            self.source_dispatch_count
                .checked_add(1)
                .ok_or(TransferError::TransferIncomplete)?
        } else if caller == self.direction.destination() {
            self.destination_dispatch_count
                .checked_add(1)
                .ok_or(TransferError::TransferIncomplete)?
        } else {
            return Err(TransferError::WrongOwner);
        };
        self.records
            .insert(record.idempotency_alias.clone(), record);
        if is_source {
            self.source_dispatch_count = next_count;
        } else {
            self.destination_dispatch_count = next_count;
        }
        Ok(())
    }

    /// A restart preserves the single-owner phase and retained ledger exactly.
    /// It does not acknowledge activation, renew fresh authority, or dispatch.
    pub fn restart(&mut self, caller: AuthorityOwner) -> Result<(), TransferError> {
        if caller != self.current_owner {
            return Err(TransferError::WrongOwner);
        }
        if self.fresh_destination_authority
            && (self.phase == TransferPhase::Ready || self.phase == TransferPhase::Completed)
        {
            self.phase = TransferPhase::Active;
        }
        self.fresh_destination_authority = false;
        Ok(())
    }

    /// Restart/abort recovery is permitted only with durable proof that no
    /// activation occurred and after source reconciliation. It never replays
    /// an effect; it only returns the source to a freshly validated owner.
    pub fn resume_source_after_abort(
        &mut self,
        caller: AuthorityOwner,
        durable_proof_no_activation: bool,
        reconciled: bool,
    ) -> Result<(), TransferError> {
        if self.phase != TransferPhase::Aborted {
            return Err(TransferError::InvalidPhase);
        }
        if caller != self.current_owner
            || !durable_proof_no_activation
            || !reconciled
            || self.activation_committed
        {
            return Err(TransferError::ActivationAlreadyCommitted);
        }
        self.fresh_destination_authority = false;
        self.current_owner = self.direction.source();
        self.source_epoch = self
            .source_epoch
            .checked_add(1)
            .ok_or(TransferError::TransferIncomplete)?;
        self.phase = TransferPhase::Requested;
        self.source_sealed = false;
        self.reconciliation_complete = false;
        self.bundle_exported = false;
        self.destination_staged = false;
        self.commit_authorized = false;
        self.activation_acknowledged = false;
        self.transfer_incomplete = false;
        Ok(())
    }

    pub fn mark_incomplete(&mut self) {
        self.transfer_incomplete = true;
    }

    pub fn make_bundle(&self) -> TransferBundle {
        let records: Vec<_> = self.records.values().cloned().collect();
        let records_hash = mock_digest(
            &records
                .iter()
                .map(|record| record.record_hash.as_str())
                .collect::<Vec<_>>()
                .join("|"),
        );
        let mut manifest = TransferManifest {
            schema: "mgo.authority-transfer.v1".to_string(),
            target_lineage_id: self.target_lineage_id.clone(),
            source_target_id: self.source_target_id.clone(),
            destination_target_id: self.destination_target_id.clone(),
            transfer_id: self.transfer_id.clone(),
            source_owner: self.direction.source(),
            destination_owner: self.direction.destination(),
            record_count: records.len(),
            records_hash: records_hash.clone(),
            manifest_hash: String::new(),
            authenticated: true,
            encrypted: true,
        };
        manifest.manifest_hash = transfer_manifest_digest(&manifest, &records_hash);
        TransferBundle { manifest, records }
    }

    fn require_phase(&self, expected: TransferPhase) -> Result<(), TransferError> {
        if self.phase == expected {
            Ok(())
        } else {
            Err(TransferError::InvalidPhase)
        }
    }

    fn require_source(&self, caller: AuthorityOwner) -> Result<(), TransferError> {
        if caller == self.direction.source() {
            Ok(())
        } else {
            Err(TransferError::WrongOwner)
        }
    }
}

/// A deterministic placeholder digest for mock integrity sentinels. This is not
/// cryptographic authentication and is never presented as production security.
pub fn mock_digest(value: &str) -> String {
    let mut hash = 0xcbf29ce484222325_u64;
    for byte in value.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("mock-fnv1a64-{hash:016x}")
}

fn transfer_manifest_digest(manifest: &TransferManifest, records_hash: &str) -> String {
    mock_digest(&format!(
        "{}|{}|{}|{}|{}|{}|{}|{}",
        manifest.target_lineage_id,
        manifest.source_target_id,
        manifest.destination_target_id,
        manifest.transfer_id,
        manifest.source_owner.as_str(),
        manifest.destination_owner.as_str(),
        manifest.record_count,
        records_hash
    ))
}

pub fn validate_bundle(
    bundle: &TransferBundle,
    expected_lineage: &str,
    expected_source_target_id: &str,
    expected_destination_target_id: &str,
    expected_transfer_id: &str,
    fault: ImportFault,
) -> Result<(), TransferError> {
    if fault == ImportFault::Unauthenticated {
        return Err(TransferError::TransferRejected);
    }
    if fault != ImportFault::None {
        return Err(TransferError::TransferIncomplete);
    }
    if bundle.manifest.schema != "mgo.authority-transfer.v1"
        || bundle.manifest.target_lineage_id != expected_lineage
        || bundle.manifest.source_target_id != expected_source_target_id
        || bundle.manifest.destination_target_id != expected_destination_target_id
        || bundle.manifest.source_target_id == bundle.manifest.destination_target_id
        || bundle.manifest.transfer_id != expected_transfer_id
        || !bundle.manifest.authenticated
        || !bundle.manifest.encrypted
        || bundle.records.len() != bundle.manifest.record_count
        || bundle.manifest.record_count != bundle.records.len()
    {
        return Err(TransferError::TransferIncomplete);
    }
    let mut aliases = BTreeSet::new();
    for record in &bundle.records {
        record.validate()?;
        if !aliases.insert(record.idempotency_alias.as_str()) {
            return Err(TransferError::TransferIncomplete);
        }
    }
    let records_hash = mock_digest(
        &bundle
            .records
            .iter()
            .map(|record| record.record_hash.as_str())
            .collect::<Vec<_>>()
            .join("|"),
    );
    if records_hash != bundle.manifest.records_hash {
        return Err(TransferError::IntegrityFailure);
    }
    let manifest_hash = transfer_manifest_digest(&bundle.manifest, &records_hash);
    if manifest_hash != bundle.manifest.manifest_hash {
        return Err(TransferError::IntegrityFailure);
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CrashBoundaryCase {
    pub direction: TransferDirection,
    pub boundary: TransferBoundary,
    pub phase: Option<TransferPhase>,
    pub current_owner: AuthorityOwner,
    pub dispatch_allowed: bool,
    pub expected_recovery: &'static str,
}

pub fn crash_boundary_cases() -> Vec<CrashBoundaryCase> {
    let mut cases = Vec::new();
    for direction in [
        TransferDirection::HostToPhone,
        TransferDirection::PhoneToHost,
    ] {
        for boundary in TransferBoundary::ALL {
            let phase = boundary.phase();
            let destination_activated = matches!(
                boundary,
                TransferBoundary::AfterActivationBeforeAck
                    | TransferBoundary::AfterAckBeforeReady
                    | TransferBoundary::AfterReadyBeforeCompleted
            );
            cases.push(CrashBoundaryCase {
                direction,
                boundary,
                phase,
                current_owner: if destination_activated {
                    direction.destination()
                } else {
                    direction.source()
                },
                dispatch_allowed: matches!(
                    boundary,
                    TransferBoundary::BeforeRequest | TransferBoundary::AfterRequest
                ),
                expected_recovery: if destination_activated {
                    "destination_retained_key_status_only_until_fresh_authority"
                } else if matches!(
                    boundary,
                    TransferBoundary::BeforeRequest | TransferBoundary::AfterRequest
                ) {
                    "source_remains_owner"
                } else {
                    "source_sealed_reconcile_then_resume_or_abort_with_proof"
                },
            });
        }
    }
    cases
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ImportFaultCase {
    pub direction: TransferDirection,
    pub fault: ImportFault,
    pub expected: &'static str,
    pub dispatch_allowed: bool,
}

pub fn import_fault_cases() -> Vec<ImportFaultCase> {
    let faults = [
        ImportFault::Truncated,
        ImportFault::Corrupt,
        ImportFault::Unauthenticated,
        ImportFault::MissingRecord,
        ImportFault::DuplicateRecord,
    ];
    let mut cases = Vec::new();
    for direction in [
        TransferDirection::HostToPhone,
        TransferDirection::PhoneToHost,
    ] {
        for fault in faults {
            cases.push(ImportFaultCase {
                direction,
                fault,
                expected: if fault == ImportFault::Unauthenticated {
                    "transfer_rejected_fail_closed_no_dispatch"
                } else {
                    "transfer_incomplete_fail_closed_no_dispatch"
                },
                dispatch_allowed: false,
            });
        }
    }
    cases
}

pub fn unknown_result(operation_id: &str, now: u64) -> OperationResult {
    OperationResult {
        operation_id: operation_id.to_string(),
        state: OperationState::OutcomeUnknown,
        outcome: OperationOutcome::Unknown,
        was_dispatched: WasDispatched::Unknown,
        lease_invalidated: true,
        error: Some(ErrorCode::OutcomeUnknown),
        accepted_at: now.saturating_sub(1),
        dispatched_at: None,
        finished_at: None,
        reconciled_at: Some(now),
        effect_confirmation: EffectConfirmation::Unknown,
        delivery_disposition: DeliveryDisposition::Unknown,
        held_input_cleanup: crate::model::HeldInputCleanup::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_record() -> TransferRecord {
        let mut record = TransferRecord::new_in_progress(
            "lineage-op:1",
            "alias:1",
            "hash:1",
            "operation:1",
            "recorded",
        );
        record
            .set_result(unknown_result("operation:1", 10))
            .unwrap();
        record
    }

    #[test]
    fn both_transfer_directions_have_every_crash_boundary() {
        assert_eq!(crash_boundary_cases().len(), 22);
        assert_eq!(import_fault_cases().len(), 10);
    }

    #[test]
    fn lost_activation_ack_never_revives_source_dispatch() {
        let mut transfer = AuthorityTransfer::new(
            TransferDirection::HostToPhone,
            "transfer:1",
            "lineage:1",
            vec![sample_record()],
        )
        .unwrap();
        transfer
            .seal_source(AuthorityOwner::HostClaimAuthority)
            .unwrap();
        transfer
            .reconcile(AuthorityOwner::HostClaimAuthority)
            .unwrap();
        let bundle = transfer.export(AuthorityOwner::HostClaimAuthority).unwrap();
        transfer
            .stage(
                AuthorityOwner::PhoneResidentAuthority,
                &bundle,
                ImportFault::None,
            )
            .unwrap();
        transfer
            .authorize_commit(AuthorityOwner::HostClaimAuthority)
            .unwrap();
        transfer
            .activate(AuthorityOwner::PhoneResidentAuthority, true)
            .unwrap();
        assert!(!transfer.may_dispatch(AuthorityOwner::HostClaimAuthority, false, true));
        assert!(!transfer.may_dispatch(AuthorityOwner::PhoneResidentAuthority, false, true));
        assert!(transfer.lookup_retained("alias:1").unwrap().is_some());
        assert_eq!(transfer.activation_commit_count, 1);
        assert!(transfer.activation_receipt.is_some());
        let receipt = transfer
            .resolve_lost_activation_ack(AuthorityOwner::PhoneResidentAuthority)
            .unwrap();
        assert_eq!(receipt.commit_sequence, 1);
        assert_eq!(transfer.activation_commit_count, 1);
        assert!(transfer.activation_acknowledged);
        assert!(!transfer.may_dispatch(AuthorityOwner::HostClaimAuthority, false, true));
        assert!(!transfer.may_dispatch(AuthorityOwner::PhoneResidentAuthority, false, true));
    }

    #[test]
    fn unauthenticated_import_is_rejected_not_incomplete() {
        let mut transfer = AuthorityTransfer::new(
            TransferDirection::HostToPhone,
            "transfer:rejected",
            "lineage:rejected",
            vec![sample_record()],
        )
        .unwrap();
        transfer
            .seal_source(AuthorityOwner::HostClaimAuthority)
            .unwrap();
        transfer
            .reconcile(AuthorityOwner::HostClaimAuthority)
            .unwrap();
        let bundle = transfer.export(AuthorityOwner::HostClaimAuthority).unwrap();
        assert_eq!(
            transfer.stage(
                AuthorityOwner::PhoneResidentAuthority,
                &bundle,
                ImportFault::Unauthenticated,
            ),
            Err(TransferError::TransferRejected)
        );
    }

    #[test]
    fn incomplete_transfer_never_dispatches() {
        let mut transfer = AuthorityTransfer::new(
            TransferDirection::PhoneToHost,
            "transfer:2",
            "lineage:2",
            vec![sample_record()],
        )
        .unwrap();
        transfer.mark_incomplete();
        assert!(!transfer.may_dispatch(AuthorityOwner::PhoneResidentAuthority, false, true));
        assert!(!transfer.may_dispatch(AuthorityOwner::HostClaimAuthority, false, true));
    }

    fn advance_to_ready(transfer: &mut AuthorityTransfer, direction: TransferDirection) {
        let source = direction.source();
        let destination = direction.destination();
        transfer.seal_source(source).unwrap();
        transfer.reconcile(source).unwrap();
        let bundle = transfer.export(source).unwrap();
        transfer
            .stage(destination, &bundle, ImportFault::None)
            .unwrap();
        transfer.authorize_commit(source).unwrap();
        transfer.activate(destination, false).unwrap();
        transfer.mark_ready(destination, true).unwrap();
    }

    #[test]
    fn dispatch_alias_is_durable_and_retained_same_key_never_redispatches() {
        for direction in [
            TransferDirection::HostToPhone,
            TransferDirection::PhoneToHost,
        ] {
            let mut transfer = AuthorityTransfer::new(
                direction,
                "transfer:retained",
                "lineage:retained",
                vec![sample_record()],
            )
            .unwrap();
            let record = TransferRecord::new_in_progress(
                "lineage:new",
                "alias:new",
                "hash:new",
                "operation:new",
                "mock-dispatch-intent",
            );
            transfer
                .record_dispatch(direction.source(), record)
                .unwrap();
            advance_to_ready(&mut transfer, direction);
            transfer.complete(direction.destination()).unwrap();
            transfer.restart(direction.destination()).unwrap();
            let before = (
                transfer.source_dispatch_count,
                transfer.destination_dispatch_count,
            );
            assert!(transfer.lookup_retained("alias:new").unwrap().is_some());
            assert!(transfer
                .submit_retained("alias:new", "hash:new")
                .unwrap()
                .is_none());
            assert_eq!(
                transfer.submit_retained("alias:new", "different-payload"),
                Err(TransferError::AliasConflict)
            );
            assert!(!transfer.may_dispatch(direction.destination(), true, true));
            assert_eq!(
                (
                    transfer.source_dispatch_count,
                    transfer.destination_dispatch_count
                ),
                before
            );
        }
    }

    #[test]
    fn destination_restart_requires_fresh_authority_before_new_dispatch() {
        for direction in [
            TransferDirection::HostToPhone,
            TransferDirection::PhoneToHost,
        ] {
            let mut transfer = AuthorityTransfer::new(
                direction,
                "transfer:restart",
                "lineage:restart",
                vec![sample_record()],
            )
            .unwrap();
            advance_to_ready(&mut transfer, direction);
            transfer.complete(direction.destination()).unwrap();
            transfer.restart(direction.destination()).unwrap();
            assert_eq!(transfer.phase, TransferPhase::Active);
            assert!(!transfer.may_dispatch(direction.destination(), false, true));
            transfer.mark_ready(direction.destination(), true).unwrap();
            assert!(transfer.may_dispatch(direction.destination(), false, true));
        }
    }

    #[test]
    fn source_restart_preserves_sealed_phase_and_retained_records() {
        for direction in [
            TransferDirection::HostToPhone,
            TransferDirection::PhoneToHost,
        ] {
            let mut transfer = AuthorityTransfer::new(
                direction,
                "transfer:source-restart",
                "lineage:source-restart",
                vec![sample_record()],
            )
            .unwrap();
            transfer.seal_source(direction.source()).unwrap();
            transfer.restart(direction.source()).unwrap();
            assert_eq!(transfer.phase, TransferPhase::SourceSealed);
            assert!(transfer.source_sealed);
            assert!(transfer.lookup_retained("alias:1").unwrap().is_some());
            assert!(!transfer.may_dispatch(direction.source(), false, true));
            assert!(!transfer.may_dispatch(direction.destination(), false, true));
        }
    }

    #[test]
    fn abort_recovery_requires_proof_and_never_replays() {
        for direction in [
            TransferDirection::HostToPhone,
            TransferDirection::PhoneToHost,
        ] {
            let mut transfer = AuthorityTransfer::new(
                direction,
                "transfer:abort",
                "lineage:abort",
                vec![sample_record()],
            )
            .unwrap();
            transfer.seal_source(direction.source()).unwrap();
            transfer.reconcile(direction.source()).unwrap();
            transfer.abort(direction.source(), true, true).unwrap();
            assert!(!transfer.may_dispatch(direction.source(), false, true));
            transfer
                .resume_source_after_abort(direction.source(), true, true)
                .unwrap();
            assert!(transfer.may_dispatch(direction.source(), false, true));
            assert!(transfer.lookup_retained("alias:1").unwrap().is_some());
            assert_eq!(transfer.destination_dispatch_count, 0);
        }
    }

    #[test]
    fn record_tampering_is_rejected() {
        let mut record = sample_record();
        record.canonical_hash = "tampered".into();
        assert_eq!(record.validate(), Err(TransferError::IntegrityFailure));
    }

    #[test]
    fn retained_lookup_rejects_tampering() {
        let mut transfer = AuthorityTransfer::new(
            TransferDirection::HostToPhone,
            "transfer:tampered-lookup",
            "lineage:tampered-lookup",
            vec![sample_record()],
        )
        .unwrap();
        transfer.records.get_mut("alias:1").unwrap().canonical_hash = "tampered".into();
        assert_eq!(
            transfer.lookup_retained("alias:1"),
            Err(TransferError::IntegrityFailure)
        );
    }

    #[test]
    fn dispatch_record_must_precede_effect() {
        let mut transfer = AuthorityTransfer::new(
            TransferDirection::HostToPhone,
            "transfer:pre-dispatch",
            "lineage:pre-dispatch",
            Vec::new(),
        )
        .unwrap();
        assert_eq!(
            transfer.record_dispatch(AuthorityOwner::HostClaimAuthority, sample_record()),
            Err(TransferError::TransferIncomplete)
        );
        assert_eq!(transfer.source_dispatch_count, 0);
        assert!(transfer.records.is_empty());
    }
}
