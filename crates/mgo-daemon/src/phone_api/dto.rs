//! Closed, additive wire DTOs for the daemon-local phone API.
//!
//! These types are deliberately separate from the frozen WP1 domain types. No
//! request DTO is accepted as authority: every value is converted to a typed
//! domain value and then revalidated by `SessionRuntime` at its existing
//! admission boundary.

use std::str::FromStr;

use mgo_core::phase1::{
    action::{
        ActionEnvelope, ActionPayload, ActionPostcondition, ActionPrecondition, Deadline,
        HeldInputKind, HeldInputPlan, LaunchTarget, ObservationPredicate, SensitiveText,
        WaitPredicate, WaitTimeoutBehavior,
    },
    capability::{EvidenceKind, EvidenceReference, Sha256},
    domain::{AuthorityScope, ControlDirection, DeploymentMode, TargetKind},
    error::{ContractError, ErrorCode, ProtocolError},
    human::{
        ActorClass, ActorIdentity, CredentialProof, HumanActionKind, HumanActionRequest,
        HumanActionScope, HumanTakeoverCredential, HumanTakeoverRequest,
    },
    identity::*,
    observation::UiNodeReference,
    session::DeviceSession,
};
use serde::Deserialize;

use super::{
    MAX_HUMAN_CREDENTIAL_TTL_MS, MAX_PHONE_API_ABSOLUTE_TIME_AHEAD_MS, MAX_PHONE_API_TIMEOUT_MS,
    PhoneApiError,
};
use crate::host_runtime::{claim::ClaimRequest, runtime::HumanActionSubmission};

/// The eight phone API routes.
///
/// `submit_ai` and `human_takeover` carry the two largest payloads and are
/// boxed so the enum's inline size stays bounded. `Box<T>` is transparent for
/// serde, so the request bytes and the eight route names are unchanged.
#[derive(Clone, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum PhoneApiRequest {
    ClaimOpen {
        api_version: String,
        request: ClaimOpenRequestWire,
    },
    SubmitAi {
        api_version: String,
        request: Box<SubmitAiRequestWire>,
    },
    DispatchNext {
        api_version: String,
        request: DispatchNextRequestWire,
    },
    HumanTakeover {
        api_version: String,
        request: Box<HumanTakeoverRequestWire>,
    },
    SubmitHuman {
        api_version: String,
        request: SubmitHumanRequestWire,
    },
    ReleaseHumanGrant {
        api_version: String,
        request: ReleaseHumanGrantRequestWire,
    },
    EmergencyFence {
        api_version: String,
        request: EmergencyFenceRequestWire,
    },
    Recover {
        api_version: String,
        request: RecoverRequestWire,
    },
}

impl PhoneApiRequest {
    pub fn api_version(&self) -> &str {
        match self {
            Self::ClaimOpen { api_version, .. }
            | Self::SubmitAi { api_version, .. }
            | Self::DispatchNext { api_version, .. }
            | Self::HumanTakeover { api_version, .. }
            | Self::SubmitHuman { api_version, .. }
            | Self::ReleaseHumanGrant { api_version, .. }
            | Self::EmergencyFence { api_version, .. }
            | Self::Recover { api_version, .. } => api_version,
        }
    }
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClaimOpenRequestWire {
    pub device_id: String,
    pub session_id: String,
    pub claim_id: String,
    pub actor_id: String,
    pub daemon_instance_id: String,
    pub os_user_id: String,
    pub os_session_id: String,
    pub transport_generation: u64,
    pub fence_epoch: u64,
    pub session_generation: u64,
    pub capability_revision: u64,
    pub backend_exclusivity: EvidenceReferenceWire,
}

impl ClaimOpenRequestWire {
    pub fn into_parts(
        self,
        now: MonotonicMillis,
        at: TimestampMs,
    ) -> Result<(ClaimRequest, SessionGeneration, CapabilityRevision), PhoneApiError> {
        if self.session_generation == 0 || self.capability_revision == 0 {
            return Err(PhoneApiError::invalid());
        }
        let device_id = opaque(self.device_id)?;
        reject_legacy_local(&device_id)?;
        let request = ClaimRequest {
            device_id,
            session_id: opaque(self.session_id)?,
            claim_id: opaque(self.claim_id)?,
            actor_id: opaque(self.actor_id)?,
            daemon_instance_id: opaque(self.daemon_instance_id)?,
            os_user_id: opaque(self.os_user_id)?,
            os_session_id: opaque(self.os_session_id)?,
            transport_generation: TransportGeneration::new(self.transport_generation),
            fence_epoch: FenceEpoch::new(self.fence_epoch),
            now,
            backend_exclusivity: self.backend_exclusivity.into_domain()?,
        };
        if request.backend_exclusivity.observed_at > at {
            return Err(PhoneApiError::invalid());
        }
        Ok((
            request,
            SessionGeneration::new(self.session_generation),
            CapabilityRevision::new(self.capability_revision),
        ))
    }
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubmitAiRequestWire {
    pub operation_id: String,
    pub device_id: String,
    pub authority_scope: AuthorityScopeWire,
    pub target_id: String,
    pub surface_id: Option<String>,
    pub session_id: String,
    pub claim_id: String,
    pub claim_epoch: u64,
    pub fence_epoch: u64,
    pub actor: AiActorWire,
    pub action: ActionPayloadWire,
    pub preconditions: Vec<ActionPreconditionWire>,
    pub wait_predicate: Option<WaitPredicateWire>,
    pub postconditions: Vec<ActionPostconditionWire>,
    pub held_inputs: Vec<HeldInputPlanWire>,
    pub deadline: DeadlineWire,
    pub timeout_ms: u64,
    pub idempotency_key: String,
    pub request_id: String,
    pub correlation_id: String,
    pub cancellation_token: Option<String>,
}

impl SubmitAiRequestWire {
    pub fn into_envelope(
        self,
        now: MonotonicMillis,
        at: TimestampMs,
    ) -> Result<ActionEnvelope, PhoneApiError> {
        if self.timeout_ms == 0 || self.timeout_ms > MAX_PHONE_API_TIMEOUT_MS {
            return Err(PhoneApiError::Protocol(ProtocolError::new(
                ErrorCode::DeadlineExceeded,
            )));
        }
        if self.deadline.millis <= now.0 || self.deadline.millis - now.0 > self.timeout_ms {
            return Err(PhoneApiError::Protocol(ProtocolError::new(
                ErrorCode::DeadlineExceeded,
            )));
        }
        let device_id = opaque(self.device_id)?;
        reject_legacy_local(&device_id)?;
        let envelope = ActionEnvelope {
            operation_id: opaque(self.operation_id)?,
            device_id,
            authority_scope: self.authority_scope.into_domain()?,
            target_id: opaque(self.target_id)?,
            surface_id: self.surface_id.map(opaque).transpose()?,
            session_id: opaque(self.session_id)?,
            claim_id: opaque(self.claim_id)?,
            claim_epoch: ClaimEpoch::new(self.claim_epoch),
            fence_epoch: FenceEpoch::new(self.fence_epoch),
            actor: self.actor.into_domain()?,
            action: self.action.into_domain()?,
            preconditions: self
                .preconditions
                .into_iter()
                .map(ActionPreconditionWire::into_domain)
                .collect::<Result<Vec<_>, _>>()?,
            wait_predicate: self
                .wait_predicate
                .map(WaitPredicateWire::into_domain)
                .transpose()?,
            postconditions: self
                .postconditions
                .into_iter()
                .map(ActionPostconditionWire::into_domain)
                .collect::<Result<Vec<_>, _>>()?,
            held_inputs: self
                .held_inputs
                .into_iter()
                .map(HeldInputPlanWire::into_domain)
                .collect::<Result<Vec<_>, _>>()?,
            deadline: self.deadline.into_domain()?,
            timeout_ms: self.timeout_ms,
            idempotency_key: Some(opaque(self.idempotency_key)?),
            request_id: opaque(self.request_id)?,
            correlation_id: opaque(self.correlation_id)?,
            cancellation_token: self.cancellation_token.map(opaque).transpose()?,
        };
        envelope.validate_typed_constraints()?;
        validate_action_reference_bindings(
            &envelope.action,
            &envelope.device_id,
            &envelope.session_id,
            at,
        )?;
        for precondition in &envelope.preconditions {
            validate_predicate_reference_bindings(
                &precondition.predicate,
                &envelope.device_id,
                &envelope.session_id,
                at,
            )?;
        }
        if let Some(wait) = &envelope.wait_predicate {
            validate_predicate_reference_bindings(
                &wait.predicate,
                &envelope.device_id,
                &envelope.session_id,
                at,
            )?;
        }
        for postcondition in &envelope.postconditions {
            validate_predicate_reference_bindings(
                &postcondition.predicate,
                &envelope.device_id,
                &envelope.session_id,
                at,
            )?;
        }
        if envelope
            .authority_scope
            .device_id
            .as_ref()
            .is_some_and(|id| id.as_str() == "local")
        {
            return Err(PhoneApiError::invalid());
        }
        Ok(envelope)
    }
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DispatchNextRequestWire {}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HumanTakeoverRequestWire {
    pub actor: AiActorWire,
    pub credential: HumanTakeoverCredentialWire,
}

impl HumanTakeoverRequestWire {
    pub fn into_domain(
        self,
        requested_at: TimestampMs,
    ) -> Result<HumanTakeoverRequest, PhoneApiError> {
        Ok(HumanTakeoverRequest {
            actor: self.actor.into_domain()?,
            credential: self.credential.into_domain()?,
            requested_at,
        })
    }
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubmitHumanRequestWire {
    pub operation_id: String,
    pub idempotency_key: String,
    pub grant_id: String,
    pub device_id: String,
    pub session_id: String,
    pub claim_id: String,
    pub claim_epoch: u64,
    pub expected_fence_epoch: u64,
    pub action: ActionPayloadWire,
}

impl SubmitHumanRequestWire {
    pub fn into_submission(
        self,
        grant: &mgo_core::phase1::human::HumanActionGrant,
        session: &DeviceSession,
        at: TimestampMs,
    ) -> Result<HumanActionSubmission, PhoneApiError> {
        let device_id = opaque(self.device_id)?;
        reject_legacy_local(&device_id)?;
        let session_id = opaque(self.session_id)?;
        let claim_id: ClaimId = opaque(self.claim_id)?;
        let claim_epoch = ClaimEpoch::new(self.claim_epoch);
        let expected_fence_epoch = FenceEpoch::new(self.expected_fence_epoch);
        if device_id != grant.device_id || device_id != session.device_id {
            return Err(PhoneApiError::Protocol(ProtocolError::new(
                ErrorCode::StaleClaim,
            )));
        }
        if session_id != grant.session_id || session_id != session.session_id {
            return Err(PhoneApiError::Protocol(ProtocolError::new(
                ErrorCode::StaleSession,
            )));
        }
        if claim_id != grant.claim_id
            || claim_id != session.claim_id
            || claim_epoch != grant.claim_epoch
            || claim_epoch != session.claim_epoch
        {
            return Err(PhoneApiError::Protocol(ProtocolError::new(
                ErrorCode::StaleClaim,
            )));
        }
        if expected_fence_epoch != grant.fence_epoch || expected_fence_epoch != session.fence_epoch
        {
            return Err(PhoneApiError::Protocol(ProtocolError::new(
                ErrorCode::StaleFence,
            )));
        }
        let actor = ActorIdentity {
            actor_id: grant.actor_id.clone(),
            actor_class: ActorClass::HumanBrokerVerified,
            os_user_id: Some(grant.os_user_id.clone()),
            os_session_id: Some(grant.os_session_id.clone()),
            harness: None,
        };
        actor.validate()?;
        let action = self.action.into_domain()?;
        validate_action_reference_bindings(&action, &device_id, &session_id, at)?;
        Ok(HumanActionSubmission {
            operation_id: opaque(self.operation_id)?,
            idempotency_key: opaque(self.idempotency_key)?,
            request: HumanActionRequest {
                grant_id: opaque(self.grant_id)?,
                actor,
                action,
                expected_fence_epoch,
            },
        })
    }
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseHumanGrantRequestWire {
    pub grant_id: String,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EmergencyFenceRequestWire {
    pub actor: AiActorWire,
    pub device_id: String,
    pub session_id: String,
    pub claim_id: String,
    pub claim_epoch: u64,
}

impl EmergencyFenceRequestWire {
    pub fn into_domain(
        self,
        requested_at: TimestampMs,
    ) -> Result<mgo_core::phase1::human::EmergencyFenceRequest, PhoneApiError> {
        let device_id = opaque(self.device_id)?;
        reject_legacy_local(&device_id)?;
        Ok(mgo_core::phase1::human::EmergencyFenceRequest {
            actor: self.actor.into_domain()?,
            device_id,
            session_id: opaque(self.session_id)?,
            claim_id: opaque(self.claim_id)?,
            claim_epoch: ClaimEpoch::new(self.claim_epoch),
            requested_at,
        })
    }
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecoverRequestWire {}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AiActorWire {
    pub actor_class: AiActorClassWire,
    pub actor_id: String,
    pub harness: Option<HarnessMetadataWire>,
}

impl AiActorWire {
    fn into_domain(self) -> Result<ActorIdentity, PhoneApiError> {
        let actor = ActorIdentity {
            actor_id: opaque(self.actor_id)?,
            actor_class: match self.actor_class {
                AiActorClassWire::AiOrUntrustedSameUser => ActorClass::AiOrUntrustedSameUser,
            },
            os_user_id: None,
            os_session_id: None,
            harness: self
                .harness
                .map(|harness| mgo_core::phase1::human::HarnessMetadata {
                    name: harness.name,
                    run_id: harness.run_id,
                }),
        };
        actor.validate()?;
        Ok(actor)
    }
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiActorClassWire {
    AiOrUntrustedSameUser,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HarnessMetadataWire {
    pub name: String,
    pub run_id: String,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuthorityScopeWire {
    pub target_lineage_id: String,
    pub target_id: String,
    pub target_kind: TargetKindWire,
    pub deployment_mode: DeploymentModeWire,
    pub control_direction: ControlDirectionWire,
    pub device_id: Option<String>,
    pub app_id: Option<String>,
    pub surface_id: Option<String>,
    pub origin_peer_id: Option<String>,
    pub pairing_id: Option<String>,
    pub remote_principal_id: Option<String>,
    pub remote_session_generation: Option<u64>,
}

impl AuthorityScopeWire {
    fn into_domain(self) -> Result<AuthorityScope, PhoneApiError> {
        if self.remote_session_generation == Some(0) {
            return Err(PhoneApiError::invalid());
        }
        let scope = AuthorityScope {
            target_lineage_id: opaque(self.target_lineage_id)?,
            target_id: opaque(self.target_id)?,
            target_kind: self.target_kind.into_domain(),
            deployment_mode: self.deployment_mode.into_domain(),
            control_direction: self.control_direction.into_domain(),
            device_id: self
                .device_id
                .map(|value| {
                    let device_id: DeviceId = opaque(value)?;
                    reject_legacy_local(&device_id)?;
                    Ok::<_, PhoneApiError>(device_id)
                })
                .transpose()?,
            app_id: self.app_id.map(opaque).transpose()?,
            surface_id: self.surface_id.map(opaque).transpose()?,
            origin_peer_id: self.origin_peer_id.map(opaque).transpose()?,
            pairing_id: self.pairing_id.map(opaque).transpose()?,
            remote_principal_id: self.remote_principal_id.map(opaque).transpose()?,
            remote_session_generation: self.remote_session_generation.map(SessionGeneration::new),
        };
        scope.validate()?;
        Ok(scope)
    }
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetKindWire {
    DesktopApp,
    ConnectedPhone,
    PhoneAppSurface,
}

impl TargetKindWire {
    fn into_domain(self) -> TargetKind {
        match self {
            Self::DesktopApp => TargetKind::DesktopApp,
            Self::ConnectedPhone => TargetKind::ConnectedPhone,
            Self::PhoneAppSurface => TargetKind::PhoneAppSurface,
        }
    }
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeploymentModeWire {
    DesktopInstallation,
    MobileEmbedded,
}

impl DeploymentModeWire {
    fn into_domain(self) -> DeploymentMode {
        match self {
            Self::DesktopInstallation => DeploymentMode::DesktopInstallation,
            Self::MobileEmbedded => DeploymentMode::MobileEmbedded,
        }
    }
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlDirectionWire {
    LocalDesktop,
    ConnectedPhone,
    LocalPhone,
    ConnectedComputer,
}

impl ControlDirectionWire {
    fn into_domain(self) -> ControlDirection {
        match self {
            Self::LocalDesktop => ControlDirection::LocalDesktop,
            Self::ConnectedPhone => ControlDirection::ConnectedPhone,
            Self::LocalPhone => ControlDirection::LocalPhone,
            Self::ConnectedComputer => ControlDirection::ConnectedComputer,
        }
    }
}

#[derive(Clone, Deserialize)]
#[serde(
    tag = "action",
    content = "params",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum ActionPayloadWire {
    LaunchApp {
        target: LaunchTarget,
    },
    Tap {
        x: u32,
        y: u32,
    },
    Swipe {
        x1: u32,
        y1: u32,
        x2: u32,
        y2: u32,
    },
    InputText {
        text: String,
    },
    PressKey {
        key: String,
    },
    UiReference {
        reference: UiNodeReferenceWire,
        expected_revision: u64,
    },
}

impl ActionPayloadWire {
    fn into_domain(self) -> Result<ActionPayload, PhoneApiError> {
        let action = match self {
            Self::LaunchApp { target } => ActionPayload::LaunchApp { target },
            Self::Tap { x, y } => ActionPayload::Tap { x, y },
            Self::Swipe { x1, y1, x2, y2 } => ActionPayload::Swipe { x1, y1, x2, y2 },
            Self::InputText { text } => ActionPayload::InputText {
                text: SensitiveText::new(text),
            },
            Self::PressKey { key } => ActionPayload::PressKey {
                key: SensitiveText::new(key),
            },
            Self::UiReference {
                reference,
                expected_revision,
            } => ActionPayload::UiReference {
                reference: reference.into_domain()?,
                expected_revision: UiRevision::new(expected_revision),
            },
        };
        action.validate_bounds()?;
        Ok(action)
    }
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UiNodeReferenceWire {
    pub device_id: String,
    pub session_id: String,
    pub tree_id: String,
    pub revision: u64,
    pub node_id: String,
    pub expires_at_ms: u64,
}

impl UiNodeReferenceWire {
    fn into_domain(self) -> Result<UiNodeReference, PhoneApiError> {
        let device_id = opaque(self.device_id)?;
        reject_legacy_local(&device_id)?;
        Ok(UiNodeReference {
            device_id,
            session_id: opaque(self.session_id)?,
            tree_id: opaque(self.tree_id)?,
            revision: UiRevision::new(self.revision),
            node_id: opaque(self.node_id)?,
            expires_at: TimestampMs(self.expires_at_ms),
        })
    }
}

#[derive(Clone, Deserialize)]
#[serde(tag = "predicate", rename_all = "snake_case", deny_unknown_fields)]
pub enum ObservationPredicateWire {
    TargetAvailable,
    AppForeground { app_id: String },
    SurfaceFocused { surface_id: String },
    UiReferencePresent { reference: UiNodeReferenceWire },
    UiReferenceEnabled { reference: UiNodeReferenceWire },
    PermissionGranted { capability_id: String },
}

impl ObservationPredicateWire {
    fn into_domain(self) -> Result<ObservationPredicate, PhoneApiError> {
        Ok(match self {
            Self::TargetAvailable => ObservationPredicate::TargetAvailable,
            Self::AppForeground { app_id } => ObservationPredicate::AppForeground {
                app_id: opaque(app_id)?,
            },
            Self::SurfaceFocused { surface_id } => ObservationPredicate::SurfaceFocused {
                surface_id: opaque(surface_id)?,
            },
            Self::UiReferencePresent { reference } => ObservationPredicate::UiReferencePresent {
                reference: reference.into_domain()?,
            },
            Self::UiReferenceEnabled { reference } => ObservationPredicate::UiReferenceEnabled {
                reference: reference.into_domain()?,
            },
            Self::PermissionGranted { capability_id } => ObservationPredicate::PermissionGranted {
                capability_id: opaque(capability_id)?,
            },
        })
    }
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActionPreconditionWire {
    pub predicate: ObservationPredicateWire,
}

impl ActionPreconditionWire {
    fn into_domain(self) -> Result<ActionPrecondition, PhoneApiError> {
        Ok(ActionPrecondition {
            predicate: self.predicate.into_domain()?,
        })
    }
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActionPostconditionWire {
    pub predicate: ObservationPredicateWire,
}

impl ActionPostconditionWire {
    fn into_domain(self) -> Result<ActionPostcondition, PhoneApiError> {
        Ok(ActionPostcondition {
            predicate: self.predicate.into_domain()?,
        })
    }
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WaitPredicateWire {
    pub predicate: ObservationPredicateWire,
    pub timeout_ms: u64,
    pub poll_interval_ms: u64,
    pub on_timeout: WaitTimeoutBehaviorWire,
}

impl WaitPredicateWire {
    fn into_domain(self) -> Result<WaitPredicate, PhoneApiError> {
        Ok(WaitPredicate {
            predicate: self.predicate.into_domain()?,
            timeout_ms: self.timeout_ms,
            poll_interval_ms: self.poll_interval_ms,
            on_timeout: self.on_timeout.into_domain(),
        })
    }
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WaitTimeoutBehaviorWire {
    Fail,
    CancelQueued,
    PreserveUnknownIfDispatched,
}

impl WaitTimeoutBehaviorWire {
    fn into_domain(self) -> WaitTimeoutBehavior {
        match self {
            Self::Fail => WaitTimeoutBehavior::Fail,
            Self::CancelQueued => WaitTimeoutBehavior::CancelQueued,
            Self::PreserveUnknownIfDispatched => WaitTimeoutBehavior::PreserveUnknownIfDispatched,
        }
    }
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HeldInputPlanWire {
    pub kind: HeldInputKindWire,
    pub cleanup_timeout_ms: u64,
}

impl HeldInputPlanWire {
    fn into_domain(self) -> Result<HeldInputPlan, PhoneApiError> {
        Ok(HeldInputPlan {
            kind: self.kind.into_domain(),
            cleanup_timeout_ms: self.cleanup_timeout_ms,
        })
    }
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HeldInputKindWire {
    Key,
    Button,
    PointerButton,
    Gesture,
    TemporaryModal,
    TemporarySession,
}

impl HeldInputKindWire {
    fn into_domain(self) -> HeldInputKind {
        match self {
            Self::Key => HeldInputKind::Key,
            Self::Button => HeldInputKind::Button,
            Self::PointerButton => HeldInputKind::PointerButton,
            Self::Gesture => HeldInputKind::Gesture,
            Self::TemporaryModal => HeldInputKind::TemporaryModal,
            Self::TemporarySession => HeldInputKind::TemporarySession,
        }
    }
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeadlineWire {
    pub clock_id: String,
    pub millis: u64,
}

impl DeadlineWire {
    fn into_domain(self) -> Result<Deadline, PhoneApiError> {
        Ok(Deadline {
            clock_id: opaque(self.clock_id)?,
            millis: MonotonicMillis(self.millis),
        })
    }
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HumanTakeoverCredentialWire {
    pub credential_id: String,
    pub issuer: String,
    pub subject_actor_id: String,
    pub nonce: String,
    pub device_id: String,
    pub session_id: String,
    pub claim_id: String,
    pub claim_epoch: u64,
    pub os_user_id: String,
    pub os_session_id: String,
    pub issued_at_ms: u64,
    pub expires_at_ms: u64,
    pub scope: HumanActionScopeWire,
    pub proof: CredentialProofWire,
}

impl HumanTakeoverCredentialWire {
    fn into_domain(self) -> Result<HumanTakeoverCredential, PhoneApiError> {
        if self.expires_at_ms <= self.issued_at_ms
            || self.expires_at_ms - self.issued_at_ms > MAX_HUMAN_CREDENTIAL_TTL_MS
        {
            return Err(PhoneApiError::invalid());
        }
        let device_id = opaque(self.device_id)?;
        reject_legacy_local(&device_id)?;
        let credential = HumanTakeoverCredential {
            credential_id: opaque(self.credential_id)?,
            issuer: self.issuer,
            subject_actor_id: opaque(self.subject_actor_id)?,
            nonce: Nonce::new(self.nonce).map_err(PhoneApiError::from)?,
            device_id,
            session_id: opaque(self.session_id)?,
            claim_id: opaque(self.claim_id)?,
            claim_epoch: ClaimEpoch::new(self.claim_epoch),
            os_user_id: opaque(self.os_user_id)?,
            os_session_id: opaque(self.os_session_id)?,
            issued_at: TimestampMs(self.issued_at_ms),
            expires_at: TimestampMs(self.expires_at_ms),
            scope: self.scope.into_domain()?,
            proof: self.proof.into_domain()?,
        };
        credential.validate()?;
        Ok(credential)
    }
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HumanActionScopeWire {
    pub allowed_actions: Vec<HumanActionKindWire>,
}

impl HumanActionScopeWire {
    fn into_domain(self) -> Result<HumanActionScope, PhoneApiError> {
        Ok(HumanActionScope::new(
            self.allowed_actions
                .into_iter()
                .map(HumanActionKindWire::into_domain)
                .collect(),
        )?)
    }
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HumanActionKindWire {
    Tap,
    Swipe,
    InputText,
    PressKey,
    UiReference,
    Release,
}

impl HumanActionKindWire {
    fn into_domain(self) -> HumanActionKind {
        match self {
            Self::Tap => HumanActionKind::Tap,
            Self::Swipe => HumanActionKind::Swipe,
            Self::InputText => HumanActionKind::InputText,
            Self::PressKey => HumanActionKind::PressKey,
            Self::UiReference => HumanActionKind::UiReference,
            Self::Release => HumanActionKind::Release,
        }
    }
}

#[derive(Clone, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum CredentialProofWire {
    BrokerSignature { key_id: String, signature: String },
    OsAttestation { method: String, attestation: String },
}

impl CredentialProofWire {
    fn into_domain(self) -> Result<CredentialProof, PhoneApiError> {
        let proof = match self {
            Self::BrokerSignature { key_id, signature } => CredentialProof::BrokerSignature {
                key_id,
                signature: SensitiveText::new(signature),
            },
            Self::OsAttestation {
                method,
                attestation,
            } => CredentialProof::OsAttestation {
                method,
                attestation: SensitiveText::new(attestation),
            },
        };
        proof.validate()?;
        Ok(proof)
    }
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EvidenceReferenceWire {
    pub evidence_id: String,
    pub kind: EvidenceKindWire,
    pub source: String,
    pub source_version: String,
    pub observed_at_ms: u64,
    pub hash: String,
    pub interpretation: String,
}

impl EvidenceReferenceWire {
    fn into_domain(self) -> Result<EvidenceReference, PhoneApiError> {
        let evidence = EvidenceReference {
            evidence_id: opaque(self.evidence_id)?,
            kind: self.kind.into_domain(),
            source: self.source,
            source_version: self.source_version,
            observed_at: TimestampMs(self.observed_at_ms),
            hash: Sha256::from_hex(&self.hash).map_err(|_| PhoneApiError::invalid())?,
            interpretation: self.interpretation,
        };
        evidence.validate()?;
        Ok(evidence)
    }
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceKindWire {
    OfficialSource,
    MockContract,
    NamedDevice,
    RecurringRegression,
    HostIntegration,
    Release,
}

impl EvidenceKindWire {
    fn into_domain(self) -> EvidenceKind {
        match self {
            Self::OfficialSource => EvidenceKind::OfficialSource,
            Self::MockContract => EvidenceKind::MockContract,
            Self::NamedDevice => EvidenceKind::NamedDevice,
            Self::RecurringRegression => EvidenceKind::RecurringRegression,
            Self::HostIntegration => EvidenceKind::HostIntegration,
            Self::Release => EvidenceKind::Release,
        }
    }
}

fn validate_action_reference_bindings(
    action: &ActionPayload,
    device_id: &DeviceId,
    session_id: &SessionId,
    at: TimestampMs,
) -> Result<(), PhoneApiError> {
    if let ActionPayload::UiReference { reference, .. } = action {
        validate_ui_reference_binding(reference, device_id, session_id, at)?;
    }
    Ok(())
}

fn validate_predicate_reference_bindings(
    predicate: &ObservationPredicate,
    device_id: &DeviceId,
    session_id: &SessionId,
    at: TimestampMs,
) -> Result<(), PhoneApiError> {
    let reference = match predicate {
        ObservationPredicate::UiReferencePresent { reference }
        | ObservationPredicate::UiReferenceEnabled { reference } => reference,
        ObservationPredicate::TargetAvailable
        | ObservationPredicate::AppForeground { .. }
        | ObservationPredicate::SurfaceFocused { .. }
        | ObservationPredicate::PermissionGranted { .. } => return Ok(()),
    };
    validate_ui_reference_binding(reference, device_id, session_id, at)
}

fn validate_ui_reference_binding(
    reference: &UiNodeReference,
    device_id: &DeviceId,
    session_id: &SessionId,
    at: TimestampMs,
) -> Result<(), PhoneApiError> {
    if reference.device_id != *device_id || reference.session_id != *session_id {
        return Err(PhoneApiError::invalid());
    }
    if reference.expires_at <= at
        || reference.expires_at.0 - at.0 > MAX_PHONE_API_ABSOLUTE_TIME_AHEAD_MS
    {
        return Err(PhoneApiError::invalid());
    }
    Ok(())
}

fn opaque<T>(value: String) -> Result<T, PhoneApiError>
where
    T: FromStr<Err = ContractError>,
{
    value.parse().map_err(PhoneApiError::from)
}

fn reject_legacy_local(device_id: &DeviceId) -> Result<(), PhoneApiError> {
    if device_id.as_str() == "local" {
        Err(PhoneApiError::invalid())
    } else {
        Ok(())
    }
}
