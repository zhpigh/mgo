//! Phase 1 shared domain contract.
//!
//! This module is additive to the Phase 0 core. It contains no OS discovery,
//! transport, UI, media decoder, daemon IPC, or durable ledger implementation.

pub mod action;
pub mod audit;
pub mod bounds;
pub mod capability;
pub mod claim;
pub mod delivery;
pub mod domain;
pub mod error;
pub mod human;
pub mod idempotency;
pub mod identity;
pub mod interface;
pub mod observation;
pub mod result;
pub mod session;
pub mod target;
pub mod transfer;
pub mod version;

pub use action::{
    ActionAuditSummary, ActionEnvelope, ActionPayload, ActionPostcondition, ActionPrecondition,
    CancelOutcome, CancelRequest, CancelResult, Deadline, DispatchAcceptance, DispatchReceipt,
    HeldInputKind, HeldInputPlan, InputCleanupOutcome, InputCleanupResult, ObservationPredicate,
    RedactionPolicy, WaitPredicate, WaitTimeoutBehavior, redact_action,
};
pub use audit::{
    AuditActor, AuditEvent, AuditHealth, AuditRecord, FenceJournalRecord, OperationResultSummary,
    PhoneAppRuntimeEvidence, audit_admission, validate_fence_transition,
};
pub use capability::{CapabilityRecord, CapabilitySnapshot, EvidenceLevel, EvidenceReference};
pub use claim::{ClaimLease, ClaimScope, ClaimState};
pub use delivery::{
    AuthorityTransferStage, DeliveryDisposition, DestinationAuthorityState, EffectConfirmation,
    RetryAuthorityOwner, RetryDecision, RetryDisposition, RetryKeyMode, retry_decision,
};
pub use domain::{AuthorityScope, ControlDirection, DeploymentMode, TargetKind};
pub use error::{ContractError, ErrorCode, ProtocolError};
pub use human::{
    ActorClass, ActorIdentity, CredentialExpectation, EmergencyFenceDecision,
    EmergencyFenceRequest, HumanActionGrant, HumanActionScope, HumanTakeoverCredential,
    HumanTakeoverDecision, HumanTakeoverVerifier, validate_emergency_fence_decision,
    validate_takeover_decision,
};
pub use idempotency::{
    AuthorityScopedIdempotencyAuthority, CanonicalRequestHash, ClaimScopedIdempotencyAuthority,
    CurrentValidity, DispatchIntent, IdempotencyAuthorityError, IdempotencyKeyScope,
    IdempotencyLookupOutcome, IdempotencyReconcileOutcome, IdempotencyRecord,
    IdempotencyRecordState, IdempotencyReservationRequest, IdempotencyReserveOutcome,
    IdempotencyRetention, OriginalOperationScope, TargetIdempotencyLookupOutcome,
    TargetIdempotencyReconcileOutcome, TargetIdempotencyReserveOutcome, validate_claim_handle,
};
pub use identity::{
    AppId, ClaimEpoch, DeviceId, DiscoveryEvent, FenceEpoch, IdempotencyAliasId, IdempotencyKey,
    IdentityConfidence, OperationLineageId, PairingId, PeerId, RemotePrincipalId,
    SessionGeneration, SessionId, SurfaceId, TargetId, TargetLineageId, TransferId,
};
pub use interface::{
    CapabilityVisibilityRule, HarnessCapabilities, HarnessInterfacePort, HarnessNegotiationReply,
    HarnessNegotiationRequest, HarnessObservation, HarnessOperation, HarnessOutcome,
    HarnessRequest, InterfaceAuditContext, InterfaceKind, filter_capabilities_for_actor,
};
pub use observation::{
    BackpressurePolicy, FrameDeliveryToken, FrameDropReason, FrameMetadata, FrameStreamEvent,
    FrameSubscriptionKey, FrameSubscriptionRequest, TreeInvalidated, UiNodeReference,
    UiTreeSnapshot, validate_frame_stream_event, validate_tree_invalidation, validate_ui_reference,
    validate_ui_reference_with_expected, validate_ui_tree_cache_policy,
};
pub use result::{
    OperationOutcome, OperationResult, OperationState, ResultSemantics, WasDispatched,
};
pub use session::{DeviceSession, DeviceSessionState, Lease, LeaseKey};
pub use target::{
    RemoteLease, TargetAction, TargetActionEnvelope, TargetCancelRequest, TargetCancellation,
    TargetCapabilitySnapshot, TargetClaimScope, TargetDiscoveryEvent, TargetFenceRequest,
    TargetHumanGrant, TargetLease, TargetLeaseKey, TargetObservation, TargetOperationResult,
    TargetPolicySnapshot, TargetSession, TargetSessionState, TargetUiNode,
};
pub use transfer::{
    ActivationAuthorization, ActivationReceipt, ActivationStatus, ActivationStatusReply,
    DestinationAliasAuthorization, DestinationAliasProjection, DestinationAliasResolution,
    DestinationReadinessReceipt, DestinationRetryIdentity, IdempotencyAlias, SourceSealReceipt,
    TransferAuthenticator, TransferEndpoint, TransferLedgerOwner, TransferManifest, TransferPhase,
    TransferRecord, TransferRecoveryAction, TransferredOperationRecord,
    compute_original_payload_hash, resolve_destination_alias_with_record,
    validate_authenticated_manifest, validate_transfer_alias, validate_transfer_pairing_context,
};
pub use version::{CompatibilityWindow, ProtocolVersion, SchemaVersion};
