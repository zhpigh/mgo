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
