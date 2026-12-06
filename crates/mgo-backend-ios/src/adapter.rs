use std::time::Duration;

use crate::{IosError, model::*};

pub trait IosAdapter: Send + Sync + 'static {
    fn is_mock(&self) -> bool {
        false
    }
    fn capability_matrix(&self) -> Vec<CapabilityRecord>;
    fn discover(&self, timeout: Duration) -> Result<Vec<IosDeviceDescriptor>, IosError>;
    fn begin_pairing(
        &self,
        request: &PairingRequest,
        timeout: Duration,
    ) -> Result<PairingChallenge, IosError>;
    fn confirm_pairing(
        &self,
        device_id: &str,
        pairing_id: &str,
        timeout: Duration,
    ) -> Result<(), IosError>;
    fn connect(
        &self,
        device_id: &str,
        pairing_id: &str,
        session_id: u64,
        version: IosVersionWindow,
        timeout: Duration,
    ) -> Result<IosSession, IosError>;
    fn set_permission(
        &self,
        device_id: &str,
        session_id: u64,
        permission: Permission,
        decision: PermissionDecision,
        timeout: Duration,
    ) -> Result<IosSession, IosError>;
    fn observe(
        &self,
        binding: &LeaseBinding,
        kind: ObservationKind,
        timeout: Duration,
    ) -> Result<serde_json::Value, IosError>;
    fn execute_device_input(
        &self,
        request: &DeviceInputRequest,
        timeout: Duration,
    ) -> Result<(), IosError>;
    fn clipboard_get(
        &self,
        binding: &LeaseBinding,
        timeout: Duration,
    ) -> Result<Option<String>, IosError>;
    fn clipboard_set(
        &self,
        binding: &LeaseBinding,
        content: &str,
        timeout: Duration,
    ) -> Result<(), IosError>;
    fn begin_human_takeover(
        &self,
        device_id: &str,
        session_id: u64,
        grant_id: &str,
        fence: u64,
        timeout: Duration,
    ) -> Result<(), IosError>;
    fn end_human_takeover(
        &self,
        device_id: &str,
        session_id: u64,
        grant_id: &str,
        timeout: Duration,
    ) -> Result<(), IosError>;
    fn clear_human_takeover(
        &self,
        device_id: &str,
        session_id: u64,
        timeout: Duration,
    ) -> Result<(), IosError>;
    fn reconnect(
        &self,
        device_id: &str,
        pairing_id: &str,
        session_id: u64,
        version: IosVersionWindow,
        timeout: Duration,
    ) -> Result<(), IosError>;
    fn current_session(&self, _device_id: &str) -> Option<IosSession> {
        None
    }
    fn cancel(&self) {}
    fn clear_cancellation(&self) {}
    fn shutdown(&self) -> Result<(), IosError>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HumanCredentialScope {
    pub device_id: String,
    pub session_id: u64,
}

pub trait HumanTakeoverVerifier: Send + Sync + 'static {
    fn verify_and_consume(
        &self,
        credential: &HumanCredential,
        scope: &HumanCredentialScope,
    ) -> Result<(), IosError>;
}
