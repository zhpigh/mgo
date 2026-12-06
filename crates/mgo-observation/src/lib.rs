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

#[cfg(test)]
mod tests {
    use super::*;
    use mgo_core::phase1::identity::{DeviceId, FenceEpoch, SessionId};

    #[test]
    fn public_reexports_bind_to_their_module_types() {
        let scope = ObservationScope {
            authority_scope: "authority-root".into(),
            target_id: "target-root".into(),
            device_id: DeviceId::new("device-root").unwrap(),
            session_id: SessionId::new("session-root").unwrap(),
            fence_epoch: FenceEpoch::new(1),
        };
        let module_scope: crate::scope::ObservationScope = scope.clone();
        assert_eq!(module_scope, scope);

        let stable: crate::tree::StableElementId = StableElementId::new("node-root").unwrap();
        assert_eq!(stable.as_str(), "node-root");

        let module_error = crate::error::ObservationError::Unsupported;
        let root_error: ObservationError = module_error.clone();
        assert_eq!(root_error, module_error);
        let result: ObservationResult<()> = Err(root_error);
        assert_eq!(result, Err(ObservationError::Unsupported));

        let _: Option<ArtifactGrant> = None;
        let _: Option<ControlLane> = None;
        let _: Option<FrameSubscription> = None;
        let _: Option<RemoteObservationGuard> = None;
        let _: Option<StateObservationBuffer<u32>> = None;
        let _: Option<SurfaceRegistry> = None;
        let _: Option<UiTreeCache> = None;
        let _: Option<WaitEvaluation<u32>> = None;
    }
}
