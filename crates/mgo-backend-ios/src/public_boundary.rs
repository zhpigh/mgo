use std::time::Duration;

use crate::{IosError, adapter::IosAdapter, model::*};

/// Conservative public-API boundary. This adapter deliberately does not claim
/// arbitrary cross-app capture, accessibility inspection, clipboard access, or
/// input injection for a connected iPhone.
pub struct PublicPlatformBoundary;

impl PublicPlatformBoundary {
    pub fn new() -> Self {
        Self
    }
}

impl Default for PublicPlatformBoundary {
    fn default() -> Self {
        Self::new()
    }
}

impl IosAdapter for PublicPlatformBoundary {
    fn capability_matrix(&self) -> Vec<CapabilityRecord> {
        [
            (IosCapability::Discovery, "DeviceDiscoveryUI is user-mediated discovery/pairing, not arbitrary system-wide control."),
            (IosCapability::TrustedLocalPairing, "No production host-to-iPhone control transport or credential provider is implemented."),
            (IosCapability::ScreenObservation, "Public capture APIs require an eligible app context and user-mediated capture; arbitrary host capture is unavailable."),
            (IosCapability::UiTree, "UIAccessibility exposes the calling app's interface, not arbitrary cross-app UI."),
            (IosCapability::TouchInput, "No public API injects touch into arbitrary iPhone apps from a host daemon."),
            (IosCapability::KeyInput, "No public API injects keys into arbitrary iPhone apps from a host daemon."),
            (IosCapability::TextInput, "No public API injects text into arbitrary iPhone apps from a host daemon."),
            (IosCapability::ClipboardRead, "No general-purpose host API reads the iPhone system clipboard."),
            (IosCapability::ClipboardWrite, "No general-purpose host API writes the iPhone system clipboard."),
            (IosCapability::HumanTakeover, "Device-side human takeover signaling is not implemented for a real transport."),
        ]
        .into_iter()
        .map(|(capability, reason)| CapabilityRecord::platform_blocked(capability, reason))
        .collect()
    }

    fn discover(&self, _: Duration) -> Result<Vec<IosDeviceDescriptor>, IosError> {
        Err(IosError::Unsupported)
    }
    fn begin_pairing(&self, _: &PairingRequest, _: Duration) -> Result<PairingChallenge, IosError> {
        Err(IosError::Unsupported)
    }
    fn confirm_pairing(&self, _: &str, _: &str, _: Duration) -> Result<(), IosError> {
        Err(IosError::Unsupported)
    }
    fn connect(
        &self,
        _: &str,
        _: &str,
        _: u64,
        _: IosVersionWindow,
        _: Duration,
    ) -> Result<IosSession, IosError> {
        Err(IosError::Unsupported)
    }
    fn set_permission(
        &self,
        _: &str,
        _: u64,
        _: Permission,
        _: PermissionDecision,
        _: Duration,
    ) -> Result<IosSession, IosError> {
        Err(IosError::Unsupported)
    }
    fn observe(
        &self,
        _: &LeaseBinding,
        _: ObservationKind,
        _: Duration,
    ) -> Result<serde_json::Value, IosError> {
        Err(IosError::Unsupported)
    }
    fn execute_device_input(&self, _: &DeviceInputRequest, _: Duration) -> Result<(), IosError> {
        Err(IosError::Unsupported)
    }
    fn clipboard_get(&self, _: &LeaseBinding, _: Duration) -> Result<Option<String>, IosError> {
        Err(IosError::Unsupported)
    }
    fn clipboard_set(&self, _: &LeaseBinding, _: &str, _: Duration) -> Result<(), IosError> {
        Err(IosError::Unsupported)
    }
    fn begin_human_takeover(
        &self,
        _: &str,
        _: u64,
        _: &str,
        _: u64,
        _: Duration,
    ) -> Result<(), IosError> {
        Err(IosError::Unsupported)
    }
    fn end_human_takeover(&self, _: &str, _: u64, _: &str, _: Duration) -> Result<(), IosError> {
        Err(IosError::Unsupported)
    }
    fn clear_human_takeover(&self, _: &str, _: u64, _: Duration) -> Result<(), IosError> {
        Err(IosError::Unsupported)
    }
    fn reconnect(
        &self,
        _: &str,
        _: &str,
        _: u64,
        _: IosVersionWindow,
        _: Duration,
    ) -> Result<(), IosError> {
        Err(IosError::Unsupported)
    }
    fn shutdown(&self) -> Result<(), IosError> {
        Ok(())
    }
}
