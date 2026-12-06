//! Integration-root in-memory adapter for frozen target-general terminal results.
//!
//! WP3's durable host ledger currently retains the device-scoped
//! `OperationResult`; this adapter exercises the frozen `TargetOperationResult`
//! path without assigning a synthetic `DeviceId`. It is intentionally not a
//! persistent store and does not claim restart durability.

use std::collections::BTreeMap;

use mgo_core::phase1::{
    domain::AuthorityScope,
    error::ContractError,
    identity::{ActorId, OperationId},
    target::TargetOperationResult,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetainOutcome {
    Stored,
    AlreadyStored,
}

#[derive(Debug, PartialEq, Eq)]
pub enum TargetResultStoreError {
    Invalid(ContractError),
    NotTerminal,
    Conflict,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct ResultKey {
    authority_scope: AuthorityScope,
    actor_id: ActorId,
    operation_id: OperationId,
}

/// Process-local terminal-result map keyed by full target, actor, and operation.
/// Identical retries are idempotent; the same identity cannot be overwritten by
/// a conflicting result.
#[derive(Debug, Default)]
pub struct TargetResultStore {
    results: BTreeMap<ResultKey, TargetOperationResult>,
}

impl TargetResultStore {
    pub fn retain(
        &mut self,
        result: TargetOperationResult,
    ) -> Result<RetainOutcome, TargetResultStoreError> {
        result.validate().map_err(TargetResultStoreError::Invalid)?;
        if !result.state.is_terminal() {
            return Err(TargetResultStoreError::NotTerminal);
        }

        let key = ResultKey {
            authority_scope: result.authority_scope.clone(),
            actor_id: result.actor_id.clone(),
            operation_id: result.operation_id.clone(),
        };
        match self.results.get(&key) {
            Some(existing) if existing == &result => Ok(RetainOutcome::AlreadyStored),
            Some(_) => Err(TargetResultStoreError::Conflict),
            None => {
                self.results.insert(key, result);
                Ok(RetainOutcome::Stored)
            }
        }
    }

    pub fn get(
        &self,
        authority_scope: &AuthorityScope,
        actor_id: &ActorId,
        operation_id: &OperationId,
    ) -> Option<&TargetOperationResult> {
        self.results.get(&ResultKey {
            authority_scope: authority_scope.clone(),
            actor_id: actor_id.clone(),
            operation_id: operation_id.clone(),
        })
    }

    pub fn len(&self) -> usize {
        self.results.len()
    }

    pub fn is_empty(&self) -> bool {
        self.results.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mgo_core::phase1::{
        delivery::{DeliveryDisposition, EffectConfirmation},
        domain::TargetKind,
        domain::{AuthorityScope as FrozenAuthorityScope, ControlDirection},
        identity::{
            AppId, ClaimEpoch, ClaimId, DeviceId, FenceEpoch, OperationId, SessionId, TargetId,
            TargetLineageId, TimestampMs,
        },
        result::{OperationOutcome, OperationState, WasDispatched},
        version::SchemaVersion,
    };

    fn desktop_scope() -> AuthorityScope {
        FrozenAuthorityScope::local_desktop(
            TargetLineageId::new("lineage-desktop").unwrap(),
            TargetId::new("target-desktop").unwrap(),
            AppId::new("app-desktop").unwrap(),
        )
    }

    fn connected_phone_scope() -> AuthorityScope {
        AuthorityScope {
            target_lineage_id: TargetLineageId::new("lineage-phone").unwrap(),
            target_id: TargetId::new("target-phone").unwrap(),
            target_kind: TargetKind::ConnectedPhone,
            deployment_mode: mgo_core::phase1::domain::DeploymentMode::DesktopInstallation,
            control_direction: ControlDirection::ConnectedPhone,
            device_id: Some(DeviceId::new("device-phone").unwrap()),
            app_id: None,
            surface_id: None,
            origin_peer_id: None,
            pairing_id: None,
            remote_principal_id: None,
            remote_session_generation: None,
        }
    }

    fn terminal_result(scope: AuthorityScope) -> TargetOperationResult {
        TargetOperationResult {
            schema_version: SchemaVersion::RESULT_V1,
            authority_scope: scope,
            session_id: SessionId::new("session-result").unwrap(),
            claim_id: ClaimId::new("claim-result").unwrap(),
            claim_epoch: ClaimEpoch::new(1),
            fence_epoch: FenceEpoch::new(1),
            actor_id: ActorId::new("actor-result").unwrap(),
            operation_id: OperationId::new("00000000-0000-4000-8000-000000000100").unwrap(),
            state: OperationState::Completed,
            outcome: OperationOutcome::Completed,
            was_dispatched: WasDispatched::True,
            effect_confirmation: EffectConfirmation::NotRequested,
            delivery_disposition: DeliveryDisposition::DeliveredUnverified,
            lease_invalidated: false,
            error: None,
            evidence: None,
            accepted_at: TimestampMs(10),
            dispatched_at: Some(TimestampMs(11)),
            finished_at: Some(TimestampMs(12)),
            reconciled_at: None,
        }
    }

    #[test]
    fn desktop_result_is_retained_without_synthetic_device_identity() {
        let result = terminal_result(desktop_scope());
        assert!(result.authority_scope.device_id.is_none());
        result.validate().unwrap();

        let mut store = TargetResultStore::default();
        assert_eq!(store.retain(result.clone()), Ok(RetainOutcome::Stored));
        assert_eq!(
            store.get(
                &result.authority_scope,
                &result.actor_id,
                &result.operation_id
            ),
            Some(&result)
        );
    }

    #[test]
    fn connected_phone_result_retains_its_real_device_identity() {
        let result = terminal_result(connected_phone_scope());
        assert_eq!(
            result.authority_scope.device_id,
            Some(DeviceId::new("device-phone").unwrap())
        );
        let mut store = TargetResultStore::default();
        assert_eq!(store.retain(result), Ok(RetainOutcome::Stored));
        assert_eq!(store.len(), 1);
    }

    #[test]
    fn identical_retry_is_idempotent_but_conflict_cannot_overwrite() {
        let result = terminal_result(desktop_scope());
        let mut store = TargetResultStore::default();
        assert_eq!(store.retain(result.clone()), Ok(RetainOutcome::Stored));
        assert_eq!(
            store.retain(result.clone()),
            Ok(RetainOutcome::AlreadyStored)
        );
        let conflicting = TargetOperationResult {
            finished_at: Some(TimestampMs(13)),
            ..result.clone()
        };
        assert_eq!(
            store.retain(conflicting),
            Err(TargetResultStoreError::Conflict)
        );
        assert_eq!(store.len(), 1);
        assert_eq!(
            store.get(
                &result.authority_scope,
                &result.actor_id,
                &result.operation_id
            ),
            Some(&result)
        );
    }

    #[test]
    fn nonterminal_or_invalid_results_are_rejected_before_storage() {
        let pending = TargetOperationResult {
            state: OperationState::Queued,
            outcome: OperationOutcome::Pending,
            was_dispatched: WasDispatched::False,
            delivery_disposition: DeliveryDisposition::NotDelivered,
            dispatched_at: None,
            finished_at: None,
            ..terminal_result(desktop_scope())
        };
        let mut store = TargetResultStore::default();
        assert_eq!(
            store.retain(pending),
            Err(TargetResultStoreError::NotTerminal)
        );

        let invalid = TargetOperationResult {
            authority_scope: AuthorityScope {
                device_id: Some(DeviceId::new("invented-device").unwrap()),
                ..desktop_scope()
            },
            ..terminal_result(desktop_scope())
        };
        assert!(matches!(
            store.retain(invalid),
            Err(TargetResultStoreError::Invalid(_))
        ));
        assert!(store.is_empty());
    }
}
