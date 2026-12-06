use crate::final_contract::MockAuthorityScope;
use crate::model::{
    DeliveryDisposition, EffectConfirmation, ErrorCode, HeldInputCleanup, OperationOutcome,
    OperationResult, OperationState, WasDispatched,
};

/// In-memory evidence reference used by the frozen 18-case WP1 result suite.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MockObservationEvidence {
    pub evidence_id: String,
    pub kind: String,
    pub source: String,
    pub source_version: String,
    pub observed_at: u64,
    pub hash: String,
    pub interpretation: String,
}

impl MockObservationEvidence {
    fn valid(&self) -> bool {
        !self.evidence_id.is_empty()
            && !self.kind.is_empty()
            && !self.source.is_empty()
            && !self.source_version.is_empty()
            && self.hash.len() == 64
            && self.hash.chars().all(|value| value.is_ascii_hexdigit())
            && !self.interpretation.is_empty()
    }
}

/// Target-general result envelope. Identity is target-scoped, while every
/// observation, delivery, lease, timestamp, and lifecycle rule is shared.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetResult {
    pub schema_major: u32,
    pub schema_minor: u32,
    pub authority_scope: MockAuthorityScope,
    pub session_id: String,
    pub claim_id: String,
    pub claim_epoch: u64,
    pub fence_epoch: u64,
    pub actor_id: String,
    pub operation: OperationResult,
    pub evidence: Option<MockObservationEvidence>,
}

impl TargetResult {
    pub fn validate(&self) -> Result<(), ErrorCode> {
        if self.schema_major != 1
            || self.schema_minor != 0
            || self.session_id.is_empty()
            || self.claim_id.is_empty()
            || self.actor_id.is_empty()
            || self.operation.operation_id.is_empty()
        {
            return Err(ErrorCode::InvalidRequest);
        }
        self.authority_scope.validate()?;
        if self.evidence.as_ref().is_some_and(|item| !item.valid()) {
            return Err(ErrorCode::InvalidRequest);
        }
        let terminal = self.operation.state.is_terminal();
        if terminal != self.operation.finished_at.is_some()
            || (self.operation.state == OperationState::OutcomeUnknown)
                != self.operation.reconciled_at.is_some()
        {
            return Err(ErrorCode::InvalidRequest);
        }
        if self
            .operation
            .reconciled_at
            .is_some_and(|value| value < self.operation.accepted_at)
            || self.operation.reconciled_at.is_some_and(|value| {
                self.operation
                    .finished_at
                    .is_some_and(|finished| value < finished)
            })
            || self
                .operation
                .finished_at
                .is_some_and(|value| value < self.operation.accepted_at)
            || self
                .operation
                .dispatched_at
                .is_some_and(|value| value < self.operation.accepted_at)
            || self.operation.dispatched_at.is_some_and(|dispatched| {
                self.operation
                    .finished_at
                    .is_some_and(|finished| finished < dispatched)
            })
        {
            return Err(ErrorCode::InvalidRequest);
        }
        if self.operation.was_dispatched == WasDispatched::True
            && self.operation.dispatched_at.is_none()
            || self.operation.dispatched_at.is_some()
                && self.operation.was_dispatched != WasDispatched::True
            || self.operation.state == OperationState::Dispatched
                && (self.operation.was_dispatched != WasDispatched::True
                    || self.operation.dispatched_at.is_none())
        {
            return Err(ErrorCode::InvalidRequest);
        }
        let delivery_valid = match self.operation.delivery_disposition {
            DeliveryDisposition::NotDelivered => {
                self.operation.was_dispatched == WasDispatched::False
            }
            DeliveryDisposition::DeliveryUncertain | DeliveryDisposition::Unknown => true,
            DeliveryDisposition::DeliveredUnverified | DeliveryDisposition::DeliveredVerified => {
                self.operation.was_dispatched == WasDispatched::True
            }
        };
        let evidence_required = matches!(
            self.operation.effect_confirmation,
            EffectConfirmation::Confirmed
                | EffectConfirmation::NotObserved
                | EffectConfirmation::Contradicted
        );
        let effect_valid = (!evidence_required || self.evidence.is_some())
            && (self.operation.effect_confirmation != EffectConfirmation::Confirmed
                || self.operation.delivery_disposition == DeliveryDisposition::DeliveredVerified)
            && (self.operation.delivery_disposition != DeliveryDisposition::DeliveredVerified
                || self.operation.effect_confirmation == EffectConfirmation::Confirmed);
        if !delivery_valid || !effect_valid || !self.operation.historical_valid() {
            return Err(ErrorCode::InvalidRequest);
        }
        Ok(())
    }
}

pub(crate) fn evidence() -> MockObservationEvidence {
    MockObservationEvidence {
        evidence_id: "evidence-target".into(),
        kind: "mock_contract".into(),
        source: "mock-backend".into(),
        source_version: "1".into(),
        observed_at: 19,
        hash: "07".repeat(32),
        interpretation: "mock-observation".into(),
    }
}

fn base() -> TargetResult {
    TargetResult {
        schema_major: 1,
        schema_minor: 0,
        authority_scope: MockAuthorityScope {
            target_lineage_id: "lineage-a".into(),
            target_id: "target-desktop".into(),
            target_kind: crate::model::TargetKind::DesktopApp,
            deployment_mode: crate::model::DeploymentMode::DesktopInstallation,
            control_direction: crate::model::Direction::LocalDesktop,
            device_id: None,
            app_id: Some("app-a".into()),
            surface_id: None,
            origin_peer_id: None,
            pairing_id: None,
            remote_principal_id: None,
            remote_session_generation: None,
        },
        session_id: "session-target".into(),
        claim_id: "claim-target".into(),
        claim_epoch: 1,
        fence_epoch: 7,
        actor_id: "actor-target".into(),
        operation: OperationResult {
            operation_id: "123e4567-e89b-42d3-a456-426614174100".into(),
            state: OperationState::Completed,
            outcome: OperationOutcome::Completed,
            was_dispatched: WasDispatched::True,
            lease_invalidated: false,
            error: None,
            accepted_at: 10,
            dispatched_at: Some(12),
            finished_at: Some(20),
            reconciled_at: None,
            effect_confirmation: EffectConfirmation::NotRequested,
            delivery_disposition: DeliveryDisposition::DeliveredUnverified,
            held_input_cleanup: HeldInputCleanup::Confirmed,
        },
        evidence: None,
    }
}

pub fn target_result_checks() -> Vec<(&'static str, bool)> {
    let mut cases: Vec<(&'static str, TargetResult, bool)> = Vec::with_capacity(18);
    cases.push(("valid_without_phone_device_id", base(), true));
    let mut lease = base();
    lease.operation.lease_invalidated = true;
    cases.push(("valid_independent_lease_invalidation", lease, true));
    let mut accepted = base();
    accepted.operation.state = OperationState::Accepted;
    accepted.operation.outcome = OperationOutcome::Pending;
    accepted.operation.was_dispatched = WasDispatched::False;
    accepted.operation.delivery_disposition = DeliveryDisposition::NotDelivered;
    accepted.operation.dispatched_at = None;
    accepted.operation.finished_at = None;
    cases.push(("valid_accepted_without_fabricated_times", accepted, true));
    let mut confirmed = base();
    confirmed.operation.effect_confirmation = EffectConfirmation::Confirmed;
    confirmed.operation.delivery_disposition = DeliveryDisposition::DeliveredVerified;
    cases.push(("unevidenced_confirmed", confirmed.clone(), false));
    confirmed.evidence = Some(evidence());
    cases.push(("evidenced_confirmed", confirmed, true));
    let mut not_observed = base();
    not_observed.operation.effect_confirmation = EffectConfirmation::NotObserved;
    cases.push(("unevidenced_not_observed", not_observed, false));
    let mut contradicted = base();
    contradicted.operation.effect_confirmation = EffectConfirmation::Contradicted;
    cases.push(("unevidenced_contradicted", contradicted, false));
    let mut contradictory_confirmed = base();
    contradictory_confirmed.operation.effect_confirmation = EffectConfirmation::Confirmed;
    contradictory_confirmed.evidence = Some(evidence());
    cases.push((
        "contradictory_confirmed_delivery",
        contradictory_confirmed,
        false,
    ));
    let mut contradictory_effect = base();
    contradictory_effect.operation.delivery_disposition = DeliveryDisposition::DeliveredVerified;
    cases.push(("contradictory_verified_effect", contradictory_effect, false));
    let mut missing_dispatch = base();
    missing_dispatch.operation.dispatched_at = None;
    cases.push(("true_dispatch_requires_time", missing_dispatch, false));
    let mut early_dispatch = base();
    early_dispatch.operation.dispatched_at = Some(9);
    cases.push(("dispatch_before_acceptance", early_dispatch, false));
    let mut early_finish = base();
    early_finish.operation.finished_at = Some(11);
    cases.push(("finish_before_dispatch", early_finish, false));
    let mut missing_finish = base();
    missing_finish.operation.finished_at = None;
    cases.push(("terminal_requires_finish", missing_finish, false));
    let mut nonterminal = base();
    nonterminal.operation.state = OperationState::Dispatched;
    nonterminal.operation.outcome = OperationOutcome::Pending;
    cases.push(("nonterminal_rejects_finish", nonterminal, false));
    let mut missing_reconciliation = base();
    missing_reconciliation.operation.state = OperationState::OutcomeUnknown;
    missing_reconciliation.operation.outcome = OperationOutcome::Unknown;
    missing_reconciliation.operation.was_dispatched = WasDispatched::Unknown;
    missing_reconciliation.operation.delivery_disposition = DeliveryDisposition::Unknown;
    missing_reconciliation.operation.effect_confirmation = EffectConfirmation::Unknown;
    missing_reconciliation.operation.dispatched_at = None;
    missing_reconciliation.operation.error = Some(ErrorCode::OutcomeUnknown);
    cases.push((
        "unknown_requires_reconciliation",
        missing_reconciliation.clone(),
        false,
    ));
    missing_reconciliation.operation.reconciled_at = Some(20);
    cases.push((
        "valid_unknown_preserves_actual_reconciliation_time",
        missing_reconciliation,
        true,
    ));
    let mut early_reconciliation = base();
    early_reconciliation.operation.state = OperationState::OutcomeUnknown;
    early_reconciliation.operation.outcome = OperationOutcome::Unknown;
    early_reconciliation.operation.was_dispatched = WasDispatched::Unknown;
    early_reconciliation.operation.delivery_disposition = DeliveryDisposition::Unknown;
    early_reconciliation.operation.effect_confirmation = EffectConfirmation::Unknown;
    early_reconciliation.operation.dispatched_at = None;
    early_reconciliation.operation.error = Some(ErrorCode::OutcomeUnknown);
    early_reconciliation.operation.reconciled_at = Some(19);
    cases.push(("reconciliation_before_finish", early_reconciliation, false));
    let mut uncertain = base();
    uncertain.operation.delivery_disposition = DeliveryDisposition::DeliveryUncertain;
    cases.push((
        "adapter_dispatch_with_uncertain_backend_delivery",
        uncertain,
        true,
    ));
    cases
        .into_iter()
        .map(|(name, result, expected)| (name, expected == result.validate().is_ok()))
        .collect()
}
