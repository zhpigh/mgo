use std::collections::BTreeMap;

use mgo_core::phase1::{identity::SurfaceTokenId, observation::FrameMetadata};

use crate::{
    error::{ObservationError, ObservationResult},
    frame::QueuedFrame,
    scope::ObservationScope,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GpuCapabilities {
    pub available: bool,
    pub hardware_decode: bool,
    pub zero_copy_surface: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodecDescriptor {
    pub format_id: String,
    pub maximum_width: u32,
    pub maximum_height: u32,
    pub maximum_frame_bytes: u64,
    pub gpu: GpuCapabilities,
}

/// Adapter seam for codec discovery/decoding. It deliberately receives an
/// opaque frame lease, not bytes, and returns only an opaque decoded handle.
pub trait CodecPort {
    fn describe(&self, format_id: &str) -> Option<CodecDescriptor>;

    fn decode(&self, lease: &QueuedFrame, sink: &mut dyn DecodedFrameSink)
    -> ObservationResult<()>;
}

pub trait DecodedFrameSink {
    fn present(&mut self, handle: DecodedFrameHandle, metadata: FrameMetadata);
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DecodedFrameHandle(String);

impl DecodedFrameHandle {
    pub fn new(value: impl Into<String>) -> ObservationResult<Self> {
        let value = value.into();
        if value.is_empty() || value.len() > 256 {
            return Err(ObservationError::InvalidRequest);
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GpuSurfaceLease {
    pub surface_token_id: SurfaceTokenId,
    pub surface_generation: u64,
    pub decoded_handle: Option<DecodedFrameHandle>,
}

/// Adapter seam for GPU/surface ownership. No OS, graphics API or windowing
/// details appear in the shared observation domain.
pub trait GpuPort {
    fn capabilities(&self) -> GpuCapabilities;
    fn acquire_surface(
        &mut self,
        token: SurfaceTokenId,
        generation: u64,
    ) -> ObservationResult<GpuSurfaceLease>;
    fn release(&mut self, lease: &GpuSurfaceLease) -> ObservationResult<()>;
}

pub trait SurfaceOwnershipPort {
    fn is_current(&self, token: &SurfaceTokenId, scope: &ObservationScope) -> bool;
    fn revoke_scope(&mut self, scope: &ObservationScope) -> u64;
}

#[derive(Debug, Clone)]
struct SurfaceRecord {
    scope: ObservationScope,
    generation: u64,
}

/// Deterministic ownership registry used by mocks and adapter tests. A token is
/// bound to one exact scope and generation; reconnect never reuses it.
#[derive(Debug, Clone, Default)]
pub struct SurfaceRegistry {
    maximum_surfaces: usize,
    surfaces: BTreeMap<SurfaceTokenId, SurfaceRecord>,
}

impl SurfaceRegistry {
    pub fn new(maximum_surfaces: usize) -> Self {
        Self {
            maximum_surfaces,
            surfaces: BTreeMap::new(),
        }
    }

    pub fn register(
        &mut self,
        token: SurfaceTokenId,
        scope: ObservationScope,
        generation: u64,
    ) -> ObservationResult<()> {
        scope.validate()?;
        if generation == 0 || self.maximum_surfaces == 0 {
            return Err(ObservationError::InvalidRequest);
        }
        if self.surfaces.contains_key(&token) {
            return Err(ObservationError::InvalidRequest);
        }
        if self.surfaces.len() >= self.maximum_surfaces {
            return Err(ObservationError::PolicyLimitExceeded);
        }
        self.surfaces
            .insert(token, SurfaceRecord { scope, generation });
        Ok(())
    }

    pub fn validate(
        &self,
        token: &SurfaceTokenId,
        scope: &ObservationScope,
        expected_generation: Option<u64>,
    ) -> ObservationResult<()> {
        let record = self.surfaces.get(token).ok_or(ObservationError::Stale)?;
        if &record.scope != scope
            || expected_generation.is_some_and(|generation| generation != record.generation)
        {
            return Err(ObservationError::ScopeMismatch);
        }
        Ok(())
    }

    pub fn revoke(&mut self, token: &SurfaceTokenId) -> bool {
        self.surfaces.remove(token).is_some()
    }

    pub fn len(&self) -> usize {
        self.surfaces.len()
    }

    pub fn is_empty(&self) -> bool {
        self.surfaces.is_empty()
    }
}

impl SurfaceOwnershipPort for SurfaceRegistry {
    fn is_current(&self, token: &SurfaceTokenId, scope: &ObservationScope) -> bool {
        self.validate(token, scope, None).is_ok()
    }

    fn revoke_scope(&mut self, scope: &ObservationScope) -> u64 {
        let tokens: Vec<_> = self
            .surfaces
            .iter()
            .filter(|(_, record)| &record.scope == scope)
            .map(|(token, _)| token.clone())
            .collect();
        for token in &tokens {
            self.surfaces.remove(token);
        }
        tokens.len() as u64
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mgo_core::phase1::identity::{DeviceId, FenceEpoch, SessionId};

    fn scope() -> ObservationScope {
        ObservationScope {
            authority_scope: "authority-surface".into(),
            target_id: "target-surface".into(),
            device_id: DeviceId::new("device-surface").unwrap(),
            session_id: SessionId::new("session-surface").unwrap(),
            fence_epoch: FenceEpoch::new(1),
        }
    }

    fn scope_with(target_id: &str) -> ObservationScope {
        let mut scope = scope();
        scope.target_id = target_id.into();
        scope
    }

    fn token(value: &str) -> SurfaceTokenId {
        SurfaceTokenId::new(value).unwrap()
    }

    struct MockGpu {
        registry: SurfaceRegistry,
        scope: ObservationScope,
    }

    impl GpuPort for MockGpu {
        fn capabilities(&self) -> GpuCapabilities {
            GpuCapabilities {
                available: true,
                hardware_decode: false,
                zero_copy_surface: false,
            }
        }

        fn acquire_surface(
            &mut self,
            token: SurfaceTokenId,
            generation: u64,
        ) -> ObservationResult<GpuSurfaceLease> {
            self.registry
                .validate(&token, &self.scope, Some(generation))?;
            Ok(GpuSurfaceLease {
                surface_token_id: token,
                surface_generation: generation,
                decoded_handle: None,
            })
        }

        fn release(&mut self, lease: &GpuSurfaceLease) -> ObservationResult<()> {
            self.registry.validate(
                &lease.surface_token_id,
                &self.scope,
                Some(lease.surface_generation),
            )?;
            self.registry.revoke(&lease.surface_token_id);
            Ok(())
        }
    }

    #[test]
    fn surface_registry_binds_a_token_to_one_scope_and_generation() {
        let mut registry = SurfaceRegistry::new(2);
        let surface = token("surface-main");
        assert!(registry.is_empty());

        registry.register(surface.clone(), scope(), 3).unwrap();
        assert_eq!(registry.len(), 1);
        assert!(registry.is_current(&surface, &scope()));
        registry.validate(&surface, &scope(), Some(3)).unwrap();
        registry.validate(&surface, &scope(), None).unwrap();

        assert_eq!(
            registry.validate(&surface, &scope(), Some(4)).unwrap_err(),
            ObservationError::ScopeMismatch
        );
        assert_eq!(
            registry
                .validate(&surface, &scope_with("other-target"), None)
                .unwrap_err(),
            ObservationError::ScopeMismatch
        );
        assert_eq!(
            registry
                .validate(&token("missing"), &scope(), None)
                .unwrap_err(),
            ObservationError::Stale
        );

        assert!(registry.revoke(&surface));
        assert!(!registry.revoke(&surface));
        assert!(registry.is_empty());
    }

    #[test]
    fn surface_registry_is_bounded_and_rejects_reused_tokens() {
        let mut registry = SurfaceRegistry::new(1);
        let first = token("surface-1");
        registry.register(first.clone(), scope(), 1).unwrap();
        assert_eq!(
            registry.register(first.clone(), scope(), 1).unwrap_err(),
            ObservationError::InvalidRequest
        );
        assert_eq!(
            registry
                .register(token("surface-2"), scope(), 1)
                .unwrap_err(),
            ObservationError::PolicyLimitExceeded
        );

        let mut zero_capacity = SurfaceRegistry::new(0);
        assert_eq!(
            zero_capacity
                .register(token("surface-3"), scope(), 1)
                .unwrap_err(),
            ObservationError::InvalidRequest
        );

        let mut defaulted = SurfaceRegistry::default();
        assert_eq!(
            defaulted
                .register(token("surface-4"), scope(), 1)
                .unwrap_err(),
            ObservationError::InvalidRequest
        );

        let mut generation_zero = SurfaceRegistry::new(1);
        assert_eq!(
            generation_zero
                .register(token("surface-5"), scope(), 0)
                .unwrap_err(),
            ObservationError::InvalidRequest
        );
    }

    #[test]
    fn a_reconnected_surface_token_is_never_reused_across_generations() {
        let mut registry = SurfaceRegistry::new(2);
        let surface = token("surface-reconnect");
        registry.register(surface.clone(), scope(), 1).unwrap();
        assert!(registry.revoke(&surface));

        registry.register(surface.clone(), scope(), 2).unwrap();
        assert_eq!(
            registry.validate(&surface, &scope(), Some(1)).unwrap_err(),
            ObservationError::ScopeMismatch
        );
        registry.validate(&surface, &scope(), Some(2)).unwrap();
    }

    #[test]
    fn revoke_scope_removes_only_one_exact_scope() {
        let mut registry = SurfaceRegistry::new(4);
        let first = token("surface-a");
        let second = token("surface-b");
        let foreign = token("surface-c");
        registry.register(first.clone(), scope(), 1).unwrap();
        registry.register(second.clone(), scope(), 1).unwrap();
        registry
            .register(foreign.clone(), scope_with("target-2"), 1)
            .unwrap();

        assert_eq!(registry.revoke_scope(&scope()), 2);
        assert_eq!(registry.len(), 1);
        assert!(!registry.is_current(&first, &scope()));
        assert!(!registry.is_current(&second, &scope()));
        assert!(registry.is_current(&foreign, &scope_with("target-2")));
    }

    #[test]
    fn gpu_port_cannot_mint_a_surface_lease_without_registry_authority() {
        let mut gpu = MockGpu {
            registry: SurfaceRegistry::new(4),
            scope: scope(),
        };
        let surface = token("gpu-surface");
        assert_eq!(
            gpu.acquire_surface(surface.clone(), 1).unwrap_err(),
            ObservationError::Stale
        );

        gpu.registry.register(surface.clone(), scope(), 1).unwrap();
        let lease = gpu.acquire_surface(surface.clone(), 1).unwrap();
        assert_eq!(lease.surface_token_id, surface);
        assert_eq!(lease.surface_generation, 1);
        assert!(lease.decoded_handle.is_none());
        assert_eq!(
            gpu.acquire_surface(surface.clone(), 2).unwrap_err(),
            ObservationError::ScopeMismatch
        );

        gpu.release(&lease).unwrap();
        assert!(!gpu.registry.is_current(&surface, &scope()));
        assert_eq!(
            gpu.capabilities(),
            GpuCapabilities {
                available: true,
                hardware_decode: false,
                zero_copy_surface: false,
            }
        );
    }

    #[test]
    fn decoded_frame_handle_is_bounded_to_an_opaque_identifier() {
        assert_eq!(
            DecodedFrameHandle::new("decoded-1").unwrap().as_str(),
            "decoded-1"
        );
        assert!(DecodedFrameHandle::new("d".repeat(256)).is_ok());
        assert_eq!(
            DecodedFrameHandle::new("d".repeat(257)).unwrap_err(),
            ObservationError::InvalidRequest
        );
        assert_eq!(
            DecodedFrameHandle::new(String::new()).unwrap_err(),
            ObservationError::InvalidRequest
        );
    }
}
