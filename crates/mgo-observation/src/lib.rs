//! Shared, mock-first observation components.
//!
//! This crate owns bounded observation policy and deterministic state machines;
//! native capture, OCR, codecs, GPU APIs and target authority belong to adapters.
//! It reuses WP1's wire-domain types without extending or editing `mgo-core`.

pub mod artifact;
pub mod control;
pub mod error;
pub mod frame;
pub mod ports;
pub mod remote;
pub mod scope;
pub mod state;
pub mod tree;
pub mod wait;

pub use artifact::{
    ArtifactDescriptor, ArtifactGrant, ArtifactId, ArtifactKind, ArtifactRecord,
    ArtifactTemporalMetadata, SensitiveArtifactRegistry, TemporalLink,
};
pub use control::{
    ControlClass, ControlLane, ControlLaneConfig, ControlLaneSnapshot, ControlSignal,
    EnqueueOutcome,
};
pub use error::{ObservationError, ObservationResult};
pub use frame::{
    FrameIngestOutcome, FrameQueueSnapshot, FrameSubscription, FrameSubscriptionStats, QueuedFrame,
};
pub use ports::{
    CodecDescriptor, CodecPort, DecodedFrameHandle, DecodedFrameSink, GpuCapabilities, GpuPort,
    GpuSurfaceLease, SurfaceOwnershipPort, SurfaceRegistry,
};
pub use remote::{
    RemoteObservationClass, RemoteObservationGrant, RemoteObservationGuard, RemoteObservationPolicy,
};
pub use scope::{ObservationScope, ObservationSource, ObservationStamp};
pub use state::{
    Freshness, StateObservation, StateObservationBuffer, StateObservationBufferConfig,
    StateObservationRecord,
};
pub use tree::{
    ElementProvenance, ScopedUiNodeReference, ScopedUiTree, StableElementId, StableUiElement,
    UiTreeCache, UiTreeCacheConfig,
};
pub use wait::{
    EffectConfirmation, EffectConfirmationEvidence, EffectConfirmationOptions, PredicateEvaluation,
    WaitEvaluation, WaitPredicate, confirm_effect,
};
