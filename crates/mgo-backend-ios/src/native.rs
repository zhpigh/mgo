//! The real iPhone transport adapter.
//!
//! This is the compiled [`IosAdapter`] over the usbmux, lockdown and WDA stack.
//! It is not a mock and it does not fall back to one: every unavailable
//! condition (no usbmuxd, no attached device, no trust, no WDA, no input
//! permission, an unsupported action) returns a specific [`IosError`].
//!
//! Scope is a device-scoped transport. Discovery is usbmux enumeration; input
//! is the documented WDA tap, drag, keys and hardware-button calls. It does
//! **not** claim general third-party app control, screen observation, a UI
//! tree, clipboard access or pairing-record provisioning. Those fail closed and
//! are reported as blocked in the capability matrix.
//!
//! Human takeover follows mgo's rule: beginning takeover immediately refuses
//! AI-lease input, and only a matching human grant may act until takeover ends
//! or is cleared.

use std::{
    fmt,
    sync::{Arc, Mutex},
    time::Duration,
};

use mgo_core::Action;

use crate::{
    IosError,
    adapter::IosAdapter,
    lockdown::{LockdownClient, LockdownConfig},
    model::{
        CapabilityRecord, CapabilityState, DeviceInputRequest, InputAuthority, IosCapability,
        IosDeviceDescriptor, IosSession, IosVersionWindow, LeaseBinding, ObservationKind,
        PairingChallenge, PairingRequest, Permission, PermissionDecision, PermissionState,
        TransportKind, TrustState, VerificationState, checked_timeout, validate_device_input,
    },
    transport::PortForward,
    usbmux::{DeviceDiscovery, UsbmuxClient, WDA_PORT},
    wda::WdaClient,
};

const PROTOCOL_VERSION: &str = "1.0";
const NATIVE_EVIDENCE: &str =
    "compiled usbmux/lockdown/WDA transport with deterministic loopback regressions";
const NATIVE_VERIFICATION_NOTE: &str = "No named-host device observation is recorded; compile-proved and deterministically tested only.";

/// Construction parameters for [`NativeIosAdapter`].
pub struct NativeIosConfig {
    /// The lockdown `Label` sent with each request.
    pub label: String,
    /// The host id the device must already recognise.
    pub host_id: String,
    /// The host system BUID, when one is known. Public, not a credential.
    pub system_buid: Option<String>,
    /// Whether this host has paired with the device before.
    pub previously_paired: bool,
    /// The device-side WDA port.
    pub wda_port: u16,
}

impl Default for NativeIosConfig {
    fn default() -> Self {
        Self {
            label: "mgo-ios".into(),
            host_id: "mgo-ios-host".into(),
            system_buid: None,
            previously_paired: false,
            wda_port: WDA_PORT,
        }
    }
}

impl fmt::Debug for NativeIosConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("NativeIosConfig")
            .field("label", &self.label)
            .field("host_id", &self.host_id)
            .field("system_buid_present", &self.system_buid.is_some())
            .field("previously_paired", &self.previously_paired)
            .field("wda_port", &self.wda_port)
            .finish()
    }
}

#[derive(Clone)]
struct HumanGrant {
    device_id: String,
    session_id: u64,
    grant_id: String,
    fence: u64,
}

struct NativeState {
    session: Option<IosSession>,
    wda: Option<WdaClient>,
    generation: u64,
    human_grant: Option<HumanGrant>,
    cancelled: bool,
    shutdown: bool,
}

/// The compiled iPhone transport adapter.
pub struct NativeIosAdapter {
    discovery: Arc<dyn DeviceDiscovery>,
    forward: Arc<dyn PortForward>,
    config: NativeIosConfig,
    state: Mutex<NativeState>,
}

impl NativeIosAdapter {
    /// Build an adapter over explicit seams. Tests use this to inject fake
    /// discovery and a loopback port forward.
    pub fn new(
        discovery: Arc<dyn DeviceDiscovery>,
        forward: Arc<dyn PortForward>,
        config: NativeIosConfig,
    ) -> Self {
        Self {
            discovery,
            forward,
            config,
            state: Mutex::new(NativeState {
                session: None,
                wda: None,
                generation: 0,
                human_grant: None,
                cancelled: false,
                shutdown: false,
            }),
        }
    }

    /// Build an adapter over the real usbmuxd socket.
    pub fn default_transport(config: NativeIosConfig) -> Self {
        let client = Arc::new(UsbmuxClient::default());
        let discovery: Arc<dyn DeviceDiscovery> = client.clone();
        let forward: Arc<dyn PortForward> = client;
        Self::new(discovery, forward, config)
    }

    /// Build an adapter over the real usbmuxd socket, with optional overrides
    /// from the environment.
    ///
    /// * `MGO_IOS_USBMUX_SOCKET` — an alternative usbmuxd socket path.
    /// * `MGO_IOS_HOST_ID` — the host id the device already knows.
    /// * `MGO_IOS_SYSTEM_BUID` — the host system BUID, if one is known.
    /// * `MGO_IOS_PREVIOUSLY_PAIRED` — `1`/`true` when a prior pairing exists.
    /// * `MGO_IOS_WDA_PORT` — an alternative device-side WDA port.
    ///
    /// No environment variable carries a secret; the BUID is a public host
    /// identifier and no pairing record is read or written.
    pub fn from_environment() -> Self {
        let socket = std::env::var("MGO_IOS_USBMUX_SOCKET")
            .ok()
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| crate::usbmux::DEFAULT_USBMUX_SOCKET.to_string());
        let client = Arc::new(UsbmuxClient::new(socket));
        let discovery: Arc<dyn DeviceDiscovery> = client.clone();
        let forward: Arc<dyn PortForward> = client;

        let mut config = NativeIosConfig::default();
        if let Ok(value) = std::env::var("MGO_IOS_HOST_ID")
            && !value.is_empty()
        {
            config.host_id = value;
        }
        if let Ok(value) = std::env::var("MGO_IOS_SYSTEM_BUID")
            && !value.is_empty()
        {
            config.system_buid = Some(value);
        }
        if let Ok(value) = std::env::var("MGO_IOS_PREVIOUSLY_PAIRED") {
            config.previously_paired = value == "1" || value.eq_ignore_ascii_case("true");
        }
        if let Ok(value) = std::env::var("MGO_IOS_WDA_PORT")
            && let Ok(port) = value.parse::<u16>()
        {
            config.wda_port = port;
        }
        Self::new(discovery, forward, config)
    }

    fn lockdown_config(&self) -> LockdownConfig {
        LockdownConfig {
            label: self.config.label.clone(),
            host_id: self.config.host_id.clone(),
            system_buid: self.config.system_buid.clone(),
            previously_paired: self.config.previously_paired,
        }
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, NativeState>, IosError> {
        self.state.lock().map_err(|_| IosError::BackendFailed)
    }
}

impl Default for NativeIosAdapter {
    fn default() -> Self {
        Self::default_transport(NativeIosConfig::default())
    }
}

impl IosAdapter for NativeIosAdapter {
    fn capability_matrix(&self) -> Vec<CapabilityRecord> {
        use IosCapability::*;
        vec![
            implemented(
                Discovery,
                "usbmux ListDevices over the local usbmuxd socket.",
            ),
            blocked(
                TrustedLocalPairing,
                "Pair-record provisioning is not implemented. The adapter never reads or writes a \
                 pairing record and reports PairingRequired or TrustRevoked instead.",
            ),
            blocked(
                ScreenObservation,
                "WDA screenshot/source is not implemented in this transport; observation fails closed.",
            ),
            blocked(
                UiTree,
                "The WDA accessibility source is not implemented in this transport; it fails closed.",
            ),
            implemented(
                TouchInput,
                "WDA /wda/tap and /wda/dragfromtoforduration over the usbmux port-forward seam.",
            ),
            implemented(
                KeyInput,
                "WDA /wda/pressButton for the home and volume buttons only; arbitrary keys are refused.",
            ),
            implemented(TextInput, "WDA /wda/keys."),
            blocked(
                ClipboardRead,
                "WDA pasteboard access is not implemented in this transport; it fails closed.",
            ),
            blocked(
                ClipboardWrite,
                "WDA pasteboard access is not implemented in this transport; it fails closed.",
            ),
            implemented(
                HumanTakeover,
                "Local human grant gate; beginning takeover immediately refuses AI-lease input.",
            ),
        ]
    }

    fn discover(&self, timeout: Duration) -> Result<Vec<IosDeviceDescriptor>, IosError> {
        if timeout.is_zero() {
            return Err(IosError::InvalidRequest);
        }
        let devices = self.discovery.list_devices(timeout)?;
        Ok(devices
            .into_iter()
            .map(|device| IosDeviceDescriptor {
                display_name: device.display_name(),
                device_id: device.stable_id(),
                transport: TransportKind::Usbmux,
                online: true,
                // Enumeration does not probe trust: probing would start a
                // pairing dialog. Trust is decided on connect.
                trust: TrustState::Unknown,
                protocol_version: PROTOCOL_VERSION.into(),
            })
            .collect())
    }

    fn begin_pairing(
        &self,
        _request: &PairingRequest,
        _timeout: Duration,
    ) -> Result<PairingChallenge, IosError> {
        // Pairing needs a pair-record implementation that this transport does
        // not have. It must not pretend a challenge was issued.
        Err(IosError::Unsupported)
    }

    fn confirm_pairing(
        &self,
        _device_id: &str,
        _pairing_id: &str,
        _timeout: Duration,
    ) -> Result<(), IosError> {
        Err(IosError::Unsupported)
    }

    fn connect(
        &self,
        device_id: &str,
        pairing_id: &str,
        session_id: u64,
        version: IosVersionWindow,
        timeout: Duration,
    ) -> Result<IosSession, IosError> {
        if timeout.is_zero() || device_id.is_empty() || pairing_id.is_empty() {
            return Err(IosError::InvalidRequest);
        }
        if version.major != 1 {
            return Err(IosError::VersionMismatch);
        }

        let handshake =
            LockdownClient::new(self.forward.clone(), device_id, self.lockdown_config())
                .start_session(timeout)?;
        match handshake.trust {
            TrustState::Trusted if handshake.session_active => {}
            TrustState::Revoked => return Err(IosError::TrustRevoked),
            TrustState::PairingRequired | TrustState::Unknown => {
                return Err(IosError::PairingRequired);
            }
            TrustState::Trusted => return Err(IosError::PairingRequired),
        }

        // Connect means "ready for input": the WDA session is created now so a
        // device without a running WDA fails here instead of at first input.
        let wda = WdaClient::new(self.forward.clone(), device_id, self.config.wda_port);
        wda.ensure_session(timeout)?;

        let mut state = self.lock()?;
        if state.shutdown {
            return Err(IosError::Closed);
        }
        state.generation = state.generation.saturating_add(1);
        let session = IosSession {
            device_id: device_id.to_string(),
            session_id,
            generation: state.generation,
            protocol_version: PROTOCOL_VERSION.into(),
            connected: true,
            screen_permission: PermissionState::NotRequested,
            accessibility_permission: PermissionState::NotRequested,
            input_permission: PermissionState::NotRequested,
            clipboard_permission: PermissionState::NotRequested,
        };
        state.session = Some(session.clone());
        state.wda = Some(wda);
        state.human_grant = None;
        state.cancelled = false;
        Ok(session)
    }

    fn set_permission(
        &self,
        device_id: &str,
        session_id: u64,
        permission: Permission,
        decision: PermissionDecision,
        timeout: Duration,
    ) -> Result<IosSession, IosError> {
        if timeout.is_zero() {
            return Err(IosError::InvalidRequest);
        }
        if permission != Permission::DeviceInput {
            // The other permission dimensions belong to capabilities this
            // transport does not implement, so recording a grant would be a
            // false claim.
            return Err(IosError::Unsupported);
        }
        let mut state = self.lock()?;
        if state.shutdown {
            return Err(IosError::Closed);
        }
        let session = state.session.as_mut().ok_or(IosError::StaleSession)?;
        if session.device_id != device_id || session.session_id != session_id {
            return Err(IosError::StaleSession);
        }
        session.input_permission = match decision {
            PermissionDecision::Grant => PermissionState::Granted,
            PermissionDecision::Deny => PermissionState::Denied,
            PermissionDecision::Revoke => PermissionState::Revoked,
        };
        let snapshot = session.clone();
        if decision != PermissionDecision::Grant {
            // Losing input permission stops AI control immediately.
            state.cancelled = true;
        }
        Ok(snapshot)
    }

    fn observe(
        &self,
        _binding: &LeaseBinding,
        _kind: ObservationKind,
        _timeout: Duration,
    ) -> Result<serde_json::Value, IosError> {
        Err(IosError::CapabilityUnavailable)
    }

    fn execute_device_input(
        &self,
        request: &DeviceInputRequest,
        timeout: Duration,
    ) -> Result<(), IosError> {
        if timeout.is_zero() {
            return Err(IosError::InvalidRequest);
        }
        validate_device_input(&request.action)?;
        let requested = checked_timeout(request.timeout_ms)?;
        let effective = timeout.min(requested);

        let (device_id, session_id) = match &request.authority {
            InputAuthority::AiLease(binding) => (binding.device_id.clone(), binding.session_id),
            InputAuthority::HumanGrant {
                device_id,
                session_id,
                ..
            } => (device_id.clone(), *session_id),
        };

        let (wda, human_grant, cancelled, input_permission) = {
            let state = self.lock()?;
            if state.shutdown {
                return Err(IosError::Closed);
            }
            let session = state.session.as_ref().ok_or(IosError::StaleSession)?;
            if session.device_id != device_id || session.session_id != session_id {
                return Err(IosError::StaleSession);
            }
            let wda = state
                .wda
                .as_ref()
                .cloned()
                .ok_or(IosError::TransportDisconnected)?;
            (
                wda,
                state.human_grant.clone(),
                state.cancelled,
                session.input_permission,
            )
        };

        if input_permission != PermissionState::Granted {
            return Err(IosError::PermissionDenied);
        }

        match &request.authority {
            InputAuthority::AiLease(_) => {
                if human_grant.is_some() {
                    return Err(IosError::HumanActionNotAuthorized);
                }
                if cancelled {
                    return Err(IosError::Cancelled);
                }
            }
            InputAuthority::HumanGrant {
                grant_id, fence, ..
            } => {
                let grant = human_grant
                    .as_ref()
                    .ok_or(IosError::HumanActionNotAuthorized)?;
                if grant.grant_id != *grant_id
                    || grant.fence != *fence
                    || grant.device_id != device_id
                    || grant.session_id != session_id
                {
                    return Err(IosError::HumanActionNotAuthorized);
                }
            }
        }

        match &request.action {
            Action::Tap { x, y } => wda.tap(*x, *y, effective),
            Action::Swipe { x1, y1, x2, y2 } => wda.swipe(*x1, *y1, *x2, *y2, effective),
            Action::InputText { text } => wda.type_text(text, effective),
            Action::PressKey { key } => match button_name(key) {
                Some(name) => wda.press_button(name, effective),
                None => Err(IosError::Unsupported),
            },
        }
    }

    fn clipboard_get(
        &self,
        _binding: &LeaseBinding,
        _timeout: Duration,
    ) -> Result<Option<String>, IosError> {
        Err(IosError::CapabilityUnavailable)
    }

    fn clipboard_set(
        &self,
        _binding: &LeaseBinding,
        _content: &str,
        _timeout: Duration,
    ) -> Result<(), IosError> {
        Err(IosError::CapabilityUnavailable)
    }

    fn begin_human_takeover(
        &self,
        device_id: &str,
        session_id: u64,
        grant_id: &str,
        fence: u64,
        timeout: Duration,
    ) -> Result<(), IosError> {
        if timeout.is_zero() || grant_id.is_empty() {
            return Err(IosError::InvalidRequest);
        }
        let mut state = self.lock()?;
        if state.shutdown {
            return Err(IosError::Closed);
        }
        let session = state.session.as_ref().ok_or(IosError::StaleSession)?;
        if session.device_id != device_id || session.session_id != session_id {
            return Err(IosError::StaleSession);
        }
        state.human_grant = Some(HumanGrant {
            device_id: device_id.to_string(),
            session_id,
            grant_id: grant_id.to_string(),
            fence,
        });
        // mgo's rule: human takeover immediately stops AI control.
        state.cancelled = true;
        Ok(())
    }

    fn end_human_takeover(
        &self,
        device_id: &str,
        session_id: u64,
        grant_id: &str,
        timeout: Duration,
    ) -> Result<(), IosError> {
        if timeout.is_zero() {
            return Err(IosError::InvalidRequest);
        }
        let mut state = self.lock()?;
        if state.shutdown {
            return Err(IosError::Closed);
        }
        let session = state.session.as_ref().ok_or(IosError::StaleSession)?;
        if session.device_id != device_id || session.session_id != session_id {
            return Err(IosError::StaleSession);
        }
        let matches = state
            .human_grant
            .as_ref()
            .is_some_and(|grant| grant.grant_id == grant_id);
        if !matches {
            return Err(IosError::HumanActionNotAuthorized);
        }
        state.human_grant = None;
        state.cancelled = false;
        Ok(())
    }

    fn clear_human_takeover(
        &self,
        device_id: &str,
        session_id: u64,
        timeout: Duration,
    ) -> Result<(), IosError> {
        if timeout.is_zero() {
            return Err(IosError::InvalidRequest);
        }
        let mut state = self.lock()?;
        if state.shutdown {
            return Err(IosError::Closed);
        }
        let session = state.session.as_ref().ok_or(IosError::StaleSession)?;
        if session.device_id != device_id || session.session_id != session_id {
            return Err(IosError::StaleSession);
        }
        state.human_grant = None;
        state.cancelled = false;
        Ok(())
    }

    fn reconnect(
        &self,
        device_id: &str,
        pairing_id: &str,
        session_id: u64,
        version: IosVersionWindow,
        timeout: Duration,
    ) -> Result<(), IosError> {
        {
            let state = self.lock()?;
            if state.shutdown {
                return Err(IosError::Closed);
            }
            let current = state.session.as_ref().ok_or(IosError::StaleSession)?;
            if current.device_id != device_id {
                return Err(IosError::StaleSession);
            }
        }
        self.connect(device_id, pairing_id, session_id, version, timeout)?;
        Ok(())
    }

    fn current_session(&self, device_id: &str) -> Option<IosSession> {
        let state = self.state.lock().ok()?;
        if state.shutdown {
            return None;
        }
        state
            .session
            .as_ref()
            .filter(|session| session.device_id == device_id)
            .cloned()
    }

    fn cancel(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.cancelled = true;
        }
    }

    fn clear_cancellation(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.cancelled = false;
        }
    }

    fn shutdown(&self) -> Result<(), IosError> {
        let wda = {
            let mut state = self.lock()?;
            state.shutdown = true;
            state.session = None;
            state.human_grant = None;
            state.cancelled = true;
            state.wda.take()
        };
        if let Some(wda) = wda {
            wda.end_session(Duration::from_secs(2));
        }
        Ok(())
    }
}

fn implemented(capability: IosCapability, reason: &str) -> CapabilityRecord {
    CapabilityRecord {
        capability,
        state: CapabilityState::Implemented,
        verification: VerificationState::NotRealDeviceVerified,
        evidence: format!("{NATIVE_EVIDENCE}. {NATIVE_VERIFICATION_NOTE}"),
        reason: reason.into(),
    }
}

fn blocked(capability: IosCapability, reason: &str) -> CapabilityRecord {
    CapabilityRecord {
        capability,
        state: CapabilityState::Blocked,
        verification: VerificationState::NotRealDeviceVerified,
        evidence: "transport scope boundary; no device observation recorded".into(),
        reason: reason.into(),
    }
}

fn button_name(key: &str) -> Option<&'static str> {
    match key.to_ascii_lowercase().as_str() {
        "home" => Some("home"),
        "volume_up" | "volumeup" | "volume-up" => Some("volumeUp"),
        "volume_down" | "volumedown" | "volume-down" => Some("volumeDown"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_documented_hardware_buttons_are_accepted() {
        assert_eq!(button_name("home"), Some("home"));
        assert_eq!(button_name("HOME"), Some("home"));
        assert_eq!(button_name("volume_up"), Some("volumeUp"));
        assert_eq!(button_name("volume-down"), Some("volumeDown"));
        assert_eq!(button_name("enter"), None);
        assert_eq!(button_name(""), None);
    }

    #[test]
    fn capability_matrix_never_claims_a_real_device() {
        let adapter = NativeIosAdapter::default();
        let matrix = adapter.capability_matrix();
        assert_eq!(matrix.len(), 10);
        assert!(
            matrix
                .iter()
                .all(|record| record.verification != VerificationState::RealDeviceVerified)
        );
        assert!(matrix.iter().all(|record| !record.evidence.is_empty()));
        let touch = matrix
            .iter()
            .find(|record| record.capability == IosCapability::TouchInput)
            .unwrap();
        assert_eq!(touch.state, CapabilityState::Implemented);
        let pairing = matrix
            .iter()
            .find(|record| record.capability == IosCapability::TrustedLocalPairing)
            .unwrap();
        assert_eq!(pairing.state, CapabilityState::Blocked);
    }

    #[test]
    fn calls_before_connect_fail_closed() {
        let adapter = NativeIosAdapter::default();
        let binding = LeaseBinding {
            device_id: "device".into(),
            session_id: 1,
            lease_id: 1,
            fence: 1,
        };
        assert_eq!(
            adapter.observe(&binding, ObservationKind::Frame, Duration::from_secs(1)),
            Err(IosError::CapabilityUnavailable)
        );
        assert_eq!(
            adapter.clipboard_get(&binding, Duration::from_secs(1)),
            Err(IosError::CapabilityUnavailable)
        );
        assert_eq!(
            adapter.set_permission(
                "device",
                1,
                Permission::DeviceInput,
                PermissionDecision::Grant,
                Duration::from_secs(1),
            ),
            Err(IosError::StaleSession)
        );
        assert_eq!(
            adapter.begin_human_takeover("device", 1, "grant", 1, Duration::from_secs(1),),
            Err(IosError::StaleSession)
        );
    }

    #[test]
    fn non_input_permissions_are_refused_without_a_session() {
        let adapter = NativeIosAdapter::default();
        assert_eq!(
            adapter.set_permission(
                "device",
                1,
                Permission::Clipboard,
                PermissionDecision::Grant,
                Duration::from_secs(1),
            ),
            Err(IosError::Unsupported)
        );
    }

    /// Opt-in live probe. It is `#[ignore]` so the ordinary suite never reaches
    /// it, and it returns immediately unless the operator sets
    /// `MGO_IOS_LIVE=1`.
    ///
    /// With `MGO_IOS_LIVE=1` it performs read-only discovery and, when a device
    /// is visible, a read-only lockdown handshake. It injects input only when
    /// the operator additionally sets `MGO_IOS_LIVE_INPUT=1` and names a
    /// coordinate in `MGO_IOS_LIVE_TAP` as `x,y`.
    #[test]
    #[ignore = "opt-in live iPhone probe; requires MGO_IOS_LIVE=1 and a device"]
    fn live_probe_reports_transport_state_without_unsolicited_input() {
        if std::env::var("MGO_IOS_LIVE").as_deref() != Ok("1") {
            eprintln!("live probe skipped: set MGO_IOS_LIVE=1 to run it");
            return;
        }
        let adapter = NativeIosAdapter::from_environment();
        let devices = match adapter.discovery.list_devices(Duration::from_secs(5)) {
            Ok(devices) => devices,
            Err(error) => {
                eprintln!("live probe: usbmux discovery error {error:?}");
                return;
            }
        };
        eprintln!("live probe: {} usbmux device(s) visible", devices.len());
        for (index, device) in devices.iter().enumerate() {
            eprintln!(
                "live probe: device {index} connection={} product=0x{:04x}",
                device.connection_type, device.product_id
            );
        }
        let Some(device) = devices.first() else {
            eprintln!("live probe: no device at the usbmux layer");
            return;
        };
        let handshake = LockdownClient::new(
            adapter.forward.clone(),
            device.stable_id(),
            adapter.lockdown_config(),
        )
        .start_session(Duration::from_secs(5));
        match handshake {
            Ok(handshake) => eprintln!(
                "live probe: trust={:?} session_active={}",
                handshake.trust, handshake.session_active
            ),
            Err(error) => eprintln!("live probe: lockdown error {error:?}"),
        }

        if std::env::var("MGO_IOS_LIVE_INPUT").as_deref() != Ok("1") {
            return;
        }
        let Ok(coordinates) = std::env::var("MGO_IOS_LIVE_TAP") else {
            eprintln!("live probe: MGO_IOS_LIVE_INPUT=1 requires MGO_IOS_LIVE_TAP=x,y");
            return;
        };
        let Some((x, y)) = coordinates.split_once(',') else {
            eprintln!("live probe: MGO_IOS_LIVE_TAP must be x,y");
            return;
        };
        let (Ok(x), Ok(y)) = (x.trim().parse::<u32>(), y.trim().parse::<u32>()) else {
            eprintln!("live probe: MGO_IOS_LIVE_TAP coordinates must be unsigned integers");
            return;
        };
        let device_id = device.stable_id();
        let session = match adapter.connect(
            &device_id,
            "live-probe",
            1,
            IosVersionWindow::default(),
            Duration::from_secs(5),
        ) {
            Ok(session) => session,
            Err(error) => {
                eprintln!("live probe: connect error {error:?}");
                return;
            }
        };
        if let Err(error) = adapter.set_permission(
            &session.device_id,
            session.session_id,
            Permission::DeviceInput,
            PermissionDecision::Grant,
            Duration::from_secs(5),
        ) {
            eprintln!("live probe: permission error {error:?}");
            return;
        }
        let request = DeviceInputRequest {
            authority: InputAuthority::AiLease(LeaseBinding {
                device_id: session.device_id.clone(),
                session_id: session.session_id,
                lease_id: 1,
                fence: 1,
            }),
            action: Action::Tap { x, y },
            timeout_ms: 5_000,
            request_id: "live-probe".into(),
            correlation_id: "live-probe".into(),
        };
        match adapter.execute_device_input(&request, Duration::from_secs(5)) {
            Ok(()) => eprintln!("live probe: tap delivered"),
            Err(error) => eprintln!("live probe: tap error {error:?}"),
        }
        let _ = adapter.shutdown();
    }

    // -----------------------------------------------------------------------
    // End-to-end adapter regressions over real loopback lockdown and WDA
    // servers. No device is involved; the loopback servers are the injected
    // device-facing half.
    // -----------------------------------------------------------------------

    use std::{
        io::{Read, Write},
        net::{SocketAddr, TcpListener, TcpStream},
        sync::mpsc::{self, Receiver},
        thread,
    };

    use serde_json::{Value, json};

    use crate::{
        model::LeaseBinding,
        plist::{self, Plist},
        transport::{Duplex, PortForward, map_connect_error},
        usbmux::{DeviceDiscovery, LOCKDOWN_PORT, UsbmuxDevice, WDA_PORT},
    };

    const E2E_TIMEOUT: Duration = Duration::from_secs(1);
    const E2E_DEVICE: &str = "00008110-001A2B3C4D5E";

    struct StaticDiscovery;

    impl DeviceDiscovery for StaticDiscovery {
        fn list_devices(&self, timeout: Duration) -> Result<Vec<UsbmuxDevice>, IosError> {
            if timeout.is_zero() {
                return Err(IosError::InvalidRequest);
            }
            Ok(vec![UsbmuxDevice {
                device_id: 1,
                serial: E2E_DEVICE.into(),
                connection_type: "USB".into(),
                product_id: 4776,
                device_name: Some("iPhone".into()),
            }])
        }
    }

    struct FailingDiscovery;

    impl DeviceDiscovery for FailingDiscovery {
        fn list_devices(&self, _: Duration) -> Result<Vec<UsbmuxDevice>, IosError> {
            Err(IosError::TransportDisconnected)
        }
    }

    /// Routes the two documented device ports to two loopback servers.
    struct RoutingForward {
        lockdown: SocketAddr,
        wda: SocketAddr,
    }

    impl PortForward for RoutingForward {
        fn open(
            &self,
            _device_id: &str,
            port: u16,
            timeout: Duration,
        ) -> Result<Box<dyn Duplex>, IosError> {
            let address = match port {
                LOCKDOWN_PORT => self.lockdown,
                WDA_PORT => self.wda,
                _ => return Err(IosError::CapabilityUnavailable),
            };
            let mut stream =
                TcpStream::connect_timeout(&address, timeout).map_err(map_connect_error)?;
            stream.set_timeouts(timeout)?;
            Ok(Box::new(stream))
        }
    }

    struct FakeLockdown {
        address: SocketAddr,
        handle: Option<thread::JoinHandle<()>>,
    }

    impl FakeLockdown {
        fn start(trusted: bool) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let address = listener.local_addr().unwrap();
            let handle = thread::spawn(move || {
                let Ok((mut stream, _)) = listener.accept() else {
                    return;
                };
                for step in 0..2 {
                    read_lockdown_request(&mut stream);
                    let response = if step == 0 {
                        Plist::dict([("Type", Plist::string("com.apple.mobile.lockdown"))])
                    } else if trusted {
                        Plist::dict([
                            ("EnableSessionID", Plist::Bool(true)),
                            ("SessionID", Plist::string("fake-lockdown-session")),
                            ("ProductVersion", Plist::string("18.7.8")),
                        ])
                    } else {
                        Plist::dict([("Error", Plist::string("InvalidHostID"))])
                    };
                    let document = plist::encode(&response);
                    let _ = stream.write_all(&document);
                    let _ = stream.flush();
                }
            });
            Self {
                address,
                handle: Some(handle),
            }
        }
    }

    impl Drop for FakeLockdown {
        fn drop(&mut self) {
            // Detach rather than join: a failing test must not hang on a
            // server that is still waiting for a connection.
            drop(self.handle.take());
        }
    }

    struct RecordedHttp {
        path: String,
        body: Vec<u8>,
    }

    struct FakeWda {
        address: SocketAddr,
        requests: Receiver<RecordedHttp>,
        handle: Option<thread::JoinHandle<()>>,
    }

    impl FakeWda {
        fn start(connections: usize) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let address = listener.local_addr().unwrap();
            let (sender, requests) = mpsc::channel();
            let handle = thread::spawn(move || {
                for _ in 0..connections {
                    let Ok((mut stream, _)) = listener.accept() else {
                        break;
                    };
                    let recorded = read_http_request(&mut stream);
                    let body = if recorded.path == "/session" {
                        r#"{"value":{"sessionId":"fake-session"}}"#
                    } else {
                        r#"{"value":null,"status":0}"#
                    };
                    let _ = sender.send(recorded);
                    write_http_response(&mut stream, body);
                }
            });
            Self {
                address,
                requests,
                handle: Some(handle),
            }
        }

        fn request(&self) -> RecordedHttp {
            self.requests
                .recv_timeout(Duration::from_secs(2))
                .expect("recorded WDA request")
        }
    }

    impl Drop for FakeWda {
        fn drop(&mut self) {
            drop(self.handle.take());
        }
    }

    fn read_lockdown_request(stream: &mut TcpStream) {
        let mut buffer = Vec::new();
        let mut chunk = [0u8; 1024];
        loop {
            if buffer
                .windows(b"</plist>".len())
                .any(|window| window == b"</plist>")
            {
                return;
            }
            let read = stream.read(&mut chunk).expect("read lockdown request");
            assert_ne!(read, 0, "incomplete lockdown request");
            buffer.extend_from_slice(&chunk[..read]);
        }
    }

    fn read_http_request(stream: &mut TcpStream) -> RecordedHttp {
        let mut buffer = Vec::new();
        let mut chunk = [0u8; 1024];
        let header_end = loop {
            if let Some(index) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
                break index + 4;
            }
            let read = stream.read(&mut chunk).expect("read HTTP request");
            assert_ne!(read, 0, "incomplete HTTP request");
            buffer.extend_from_slice(&chunk[..read]);
        };
        let headers = String::from_utf8(buffer[..header_end].to_vec()).expect("ascii headers");
        let mut lines = headers.split("\r\n");
        let request_line = lines.next().expect("request line");
        let mut parts = request_line.split_whitespace();
        let _method = parts.next().expect("method");
        let path = parts.next().expect("path").to_string();
        let mut content_length = 0;
        for line in lines {
            if let Some((name, value)) = line.split_once(':')
                && name.eq_ignore_ascii_case("content-length")
            {
                content_length = value.trim().parse().expect("content length");
            }
        }
        let mut body = buffer[header_end..].to_vec();
        while body.len() < content_length {
            let read = stream.read(&mut chunk).expect("read HTTP body");
            assert_ne!(read, 0, "incomplete HTTP body");
            body.extend_from_slice(&chunk[..read]);
        }
        body.truncate(content_length);
        RecordedHttp { path, body }
    }

    fn write_http_response(stream: &mut TcpStream, body: &str) {
        let response = format!(
            "HTTP/1.1 200 X\r\n\
             Content-Type: application/json\r\n\
             Content-Length: {}\r\n\
             Connection: close\r\n\
             \r\n\
             {body}",
            body.len()
        );
        let _ = stream.write_all(response.as_bytes());
        let _ = stream.flush();
    }

    fn adapter_with(
        lockdown: &FakeLockdown,
        wda: &FakeWda,
        config: NativeIosConfig,
    ) -> NativeIosAdapter {
        NativeIosAdapter::new(
            Arc::new(StaticDiscovery),
            Arc::new(RoutingForward {
                lockdown: lockdown.address,
                wda: wda.address,
            }),
            config,
        )
    }

    fn ai_tap(x: u32, y: u32) -> DeviceInputRequest {
        DeviceInputRequest {
            authority: InputAuthority::AiLease(LeaseBinding {
                device_id: E2E_DEVICE.into(),
                session_id: 7,
                lease_id: 1,
                fence: 1,
            }),
            action: Action::Tap { x, y },
            timeout_ms: 1_000,
            request_id: "request-ai".into(),
            correlation_id: "correlation-ai".into(),
        }
    }

    fn human_tap(grant_id: &str, fence: u64, x: u32, y: u32) -> DeviceInputRequest {
        DeviceInputRequest {
            authority: InputAuthority::HumanGrant {
                device_id: E2E_DEVICE.into(),
                session_id: 7,
                grant_id: grant_id.into(),
                fence,
            },
            action: Action::Tap { x, y },
            timeout_ms: 1_000,
            request_id: "request-human".into(),
            correlation_id: "correlation-human".into(),
        }
    }

    fn connect_e2e(adapter: &NativeIosAdapter) -> Result<IosSession, IosError> {
        adapter.connect(
            E2E_DEVICE,
            "pairing-handle",
            7,
            IosVersionWindow::default(),
            E2E_TIMEOUT,
        )
    }

    #[test]
    fn native_adapter_end_to_end_over_loopback_lockdown_and_wda() {
        let lockdown = FakeLockdown::start(true);
        // Session creation, the AI tap, the human tap, and the best-effort
        // session teardown issued by shutdown.
        let wda = FakeWda::start(4);
        let adapter = adapter_with(&lockdown, &wda, NativeIosConfig::default());

        let devices = adapter.discover(E2E_TIMEOUT).expect("discovery");
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].device_id, E2E_DEVICE);
        assert_eq!(devices[0].transport, TransportKind::Usbmux);
        assert_eq!(devices[0].trust, TrustState::Unknown);

        let session = connect_e2e(&adapter).expect("connect");
        assert!(session.connected);
        assert_eq!(session.session_id, 7);
        assert_eq!(session.generation, 1);
        assert_eq!(session.input_permission, PermissionState::NotRequested);

        let session = adapter
            .set_permission(
                E2E_DEVICE,
                7,
                Permission::DeviceInput,
                PermissionDecision::Grant,
                E2E_TIMEOUT,
            )
            .expect("input permission");
        assert_eq!(session.input_permission, PermissionState::Granted);

        adapter
            .execute_device_input(&ai_tap(10, 20), E2E_TIMEOUT)
            .expect("tap reaches the fake WDA");
        let created = wda.request();
        assert_eq!(created.path, "/session");
        let tap = wda.request();
        assert_eq!(tap.path, "/session/fake-session/wda/tap");
        assert_eq!(
            tap.body,
            serde_json::to_vec(&json!({"x": 10, "y": 20})).unwrap()
        );
        assert_eq!(
            serde_json::from_slice::<Value>(&tap.body).unwrap(),
            json!({"x": 10, "y": 20})
        );

        // Human takeover immediately stops AI control; the human grant acts.
        adapter
            .begin_human_takeover(E2E_DEVICE, 7, "grant-1", 2, E2E_TIMEOUT)
            .expect("begin takeover");
        assert_eq!(
            adapter.execute_device_input(&ai_tap(30, 40), E2E_TIMEOUT),
            Err(IosError::HumanActionNotAuthorized)
        );
        adapter
            .execute_device_input(&human_tap("grant-1", 2, 1, 1), E2E_TIMEOUT)
            .expect("human tap");
        let human = wda.request();
        assert_eq!(human.path, "/session/fake-session/wda/tap");
        assert_eq!(
            human.body,
            serde_json::to_vec(&json!({"x": 1, "y": 1})).unwrap()
        );

        adapter
            .end_human_takeover(E2E_DEVICE, 7, "grant-1", E2E_TIMEOUT)
            .expect("end takeover");
        let unsupported = DeviceInputRequest {
            authority: InputAuthority::AiLease(LeaseBinding {
                device_id: E2E_DEVICE.into(),
                session_id: 7,
                lease_id: 1,
                fence: 1,
            }),
            action: Action::PressKey {
                key: "enter".into(),
            },
            timeout_ms: 1_000,
            request_id: "request-key".into(),
            correlation_id: "correlation-key".into(),
        };
        assert_eq!(
            adapter.execute_device_input(&unsupported, E2E_TIMEOUT),
            Err(IosError::Unsupported)
        );

        assert_eq!(
            adapter
                .current_session(E2E_DEVICE)
                .expect("session")
                .session_id,
            7
        );
        adapter.shutdown().expect("shutdown");
        assert!(adapter.current_session(E2E_DEVICE).is_none());
    }

    #[test]
    fn connect_reports_pairing_required_for_an_untrusted_device() {
        let lockdown = FakeLockdown::start(false);
        let wda = FakeWda::start(0);
        let adapter = adapter_with(&lockdown, &wda, NativeIosConfig::default());
        assert_eq!(connect_e2e(&adapter), Err(IosError::PairingRequired));
        assert!(adapter.current_session(E2E_DEVICE).is_none());
    }

    #[test]
    fn connect_reports_trust_revoked_for_a_previously_paired_host() {
        let lockdown = FakeLockdown::start(false);
        let wda = FakeWda::start(0);
        let adapter = adapter_with(
            &lockdown,
            &wda,
            NativeIosConfig {
                previously_paired: true,
                ..NativeIosConfig::default()
            },
        );
        assert_eq!(connect_e2e(&adapter), Err(IosError::TrustRevoked));
        assert!(adapter.current_session(E2E_DEVICE).is_none());
    }

    #[test]
    fn connect_fails_closed_when_wda_is_not_listening() {
        let lockdown = FakeLockdown::start(true);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let closed = listener.local_addr().unwrap();
        drop(listener);
        let adapter = NativeIosAdapter::new(
            Arc::new(StaticDiscovery),
            Arc::new(RoutingForward {
                lockdown: lockdown.address,
                wda: closed,
            }),
            NativeIosConfig::default(),
        );
        assert_eq!(connect_e2e(&adapter), Err(IosError::CapabilityUnavailable));
        assert!(adapter.current_session(E2E_DEVICE).is_none());
    }

    #[test]
    fn discovery_reports_a_usbmux_failure_instead_of_an_empty_success() {
        let unreachable: SocketAddr = "127.0.0.1:9".parse().unwrap();
        let adapter = NativeIosAdapter::new(
            Arc::new(FailingDiscovery),
            Arc::new(RoutingForward {
                lockdown: unreachable,
                wda: unreachable,
            }),
            NativeIosConfig::default(),
        );
        assert_eq!(
            adapter.discover(E2E_TIMEOUT),
            Err(IosError::TransportDisconnected)
        );
    }

    #[test]
    fn revoking_input_permission_stops_ai_input() {
        let lockdown = FakeLockdown::start(true);
        let wda = FakeWda::start(1);
        let adapter = adapter_with(&lockdown, &wda, NativeIosConfig::default());
        connect_e2e(&adapter).expect("connect");
        adapter
            .set_permission(
                E2E_DEVICE,
                7,
                Permission::DeviceInput,
                PermissionDecision::Grant,
                E2E_TIMEOUT,
            )
            .expect("grant");
        adapter
            .set_permission(
                E2E_DEVICE,
                7,
                Permission::DeviceInput,
                PermissionDecision::Revoke,
                E2E_TIMEOUT,
            )
            .expect("revoke");
        assert_eq!(
            adapter.execute_device_input(&ai_tap(1, 1), E2E_TIMEOUT),
            Err(IosError::PermissionDenied)
        );
    }
}
