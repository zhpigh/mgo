//! Deterministic Android transport used by source-level dispatcher regressions.
//!
//! This module intentionally contains no claim, lease, fence, idempotency,
//! audit, or human-grant authority.

use std::{
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use mgo_core::Action;

use crate::{
    AndroidError,
    device::{
        AndroidConnectRequest, AndroidDeviceDescriptor, AndroidFrame, AndroidTransport,
        AndroidUiTree, PowerCommand, TransportKind, TrustState, UiNode, WindowCommand,
    },
    transport::{ANDROID_PROTOCOL_VERSION, MAX_UI_NODES},
};

pub const MOCK_DEVICE_ID: &str = "android-mock-1";
const MOCK_PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4,
    0x89, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0x00, 0x01, 0x00, 0x00,
    0x05, 0x00, 0x01, 0x0d, 0x0a, 0x2d, 0xb4, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae,
    0x42, 0x60, 0x82,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MockFailure {
    None,
    Timeout,
    Disconnect,
    Error,
    Encoder,
}

impl MockFailure {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "none" => Some(Self::None),
            "timeout" => Some(Self::Timeout),
            "disconnect" => Some(Self::Disconnect),
            "error" => Some(Self::Error),
            "encoder" => Some(Self::Encoder),
            _ => None,
        }
    }
}

pub struct MockAndroidTransport {
    online: AtomicBool,
    calls: AtomicU64,
    sequence: AtomicU64,
    last_action: Mutex<Option<String>>,
    clipboard: Mutex<Option<String>>,
    failure: MockFailure,
    delay: Duration,
}

impl MockAndroidTransport {
    pub fn new(failure: MockFailure, delay: Duration) -> Self {
        Self {
            online: AtomicBool::new(true),
            calls: AtomicU64::new(0),
            sequence: AtomicU64::new(1),
            last_action: Mutex::new(None),
            clipboard: Mutex::new(None),
            failure,
            delay,
        }
    }

    /// Number of device-boundary inputs recorded by the mock, whether or not
    /// the configured failure then rejected them.
    pub fn calls(&self) -> u64 {
        self.calls.load(Ordering::SeqCst)
    }

    /// Redacted action kind most recently handed to the mock device boundary.
    /// Text and coordinate payloads are never retained, matching the production
    /// transport status surface.
    pub fn last_action(&self) -> Option<String> {
        self.last_action.lock().unwrap().clone()
    }

    fn record(&self, action: &str) {
        self.calls.fetch_add(1, Ordering::SeqCst);
        *self.last_action.lock().unwrap() = Some(action.to_string());
    }

    fn apply_failure(
        &self,
        timeout: Duration,
        encoder_sensitive: bool,
    ) -> Result<(), AndroidError> {
        if !self.online.load(Ordering::SeqCst) {
            return Err(AndroidError::TransportDisconnected);
        }
        match self.failure {
            MockFailure::None => {
                if self.delay > timeout {
                    std::thread::sleep(timeout);
                    Err(AndroidError::Timeout)
                } else {
                    std::thread::sleep(self.delay);
                    Ok(())
                }
            }
            MockFailure::Timeout => {
                std::thread::sleep(timeout);
                Err(AndroidError::Timeout)
            }
            MockFailure::Disconnect => {
                self.online.store(false, Ordering::SeqCst);
                Err(AndroidError::TransportDisconnected)
            }
            MockFailure::Error => Err(AndroidError::BackendFailed),
            MockFailure::Encoder if encoder_sensitive => Err(AndroidError::InvalidData),
            MockFailure::Encoder => Ok(()),
        }
    }
}

impl AndroidTransport for MockAndroidTransport {
    fn kind(&self) -> TransportKind {
        TransportKind::Mock
    }

    fn discover(&self, _: Duration) -> Result<Vec<AndroidDeviceDescriptor>, AndroidError> {
        Ok(vec![AndroidDeviceDescriptor {
            device_id: MOCK_DEVICE_ID.into(),
            transport: TransportKind::Mock,
            online: self.online.load(Ordering::SeqCst),
            trust: TrustState::Trusted,
            protocol_version: ANDROID_PROTOCOL_VERSION.into(),
        }])
    }

    fn connect(
        &self,
        request: &AndroidConnectRequest,
        timeout: Duration,
    ) -> Result<AndroidDeviceDescriptor, AndroidError> {
        if request.transport != TransportKind::Mock
            || request.device_id != MOCK_DEVICE_ID
            || request.expected_protocol_version != ANDROID_PROTOCOL_VERSION
        {
            return Err(AndroidError::InvalidRequest);
        }
        self.apply_failure(timeout, false)?;
        self.online.store(true, Ordering::SeqCst);
        Ok(AndroidDeviceDescriptor {
            device_id: MOCK_DEVICE_ID.into(),
            transport: TransportKind::Mock,
            online: true,
            trust: TrustState::Trusted,
            protocol_version: ANDROID_PROTOCOL_VERSION.into(),
        })
    }

    fn capture_frame(&self, timeout: Duration) -> Result<AndroidFrame, AndroidError> {
        self.apply_failure(timeout, true)?;
        let frame = AndroidFrame {
            sequence: self.sequence.fetch_add(1, Ordering::SeqCst),
            width: 1,
            height: 1,
            encoding: "png".into(),
            captured_at_ms: now_ms(),
            bytes: MOCK_PNG.to_vec(),
        };
        frame.validate()?;
        Ok(frame)
    }

    fn snapshot_ui_tree(&self, timeout: Duration) -> Result<AndroidUiTree, AndroidError> {
        self.apply_failure(timeout, true)?;
        let nodes = vec![UiNode {
            node_id: "node-0".into(),
            role: "android.widget.Button".into(),
            bounds: [0, 0, 1, 1],
            text: Some("mock-button".into()),
            clickable: true,
            enabled: true,
        }];
        if nodes.len() > MAX_UI_NODES {
            return Err(AndroidError::UiTreeTooLarge);
        }
        Ok(AndroidUiTree {
            revision: self.sequence.fetch_add(1, Ordering::SeqCst),
            captured_at_ms: now_ms(),
            nodes,
        })
    }

    fn execute_device_input(&self, action: &Action, timeout: Duration) -> Result<(), AndroidError> {
        self.record(action.kind());
        self.apply_failure(timeout, false)?;
        Ok(())
    }

    fn clipboard_get(&self, timeout: Duration) -> Result<Option<String>, AndroidError> {
        self.record("clipboard_get");
        self.apply_failure(timeout, false)?;
        Ok(self.clipboard.lock().unwrap().clone())
    }

    fn clipboard_set(&self, text: &str, timeout: Duration) -> Result<(), AndroidError> {
        if text.len() > 65_536 {
            return Err(AndroidError::InvalidRequest);
        }
        self.record("clipboard_set");
        self.apply_failure(timeout, false)?;
        *self.clipboard.lock().unwrap() = Some(text.to_string());
        Ok(())
    }

    fn power(&self, command: PowerCommand, timeout: Duration) -> Result<(), AndroidError> {
        self.record(match command {
            PowerCommand::Toggle => "power_toggle",
            PowerCommand::ScreenOn => "power_screen_on",
            PowerCommand::ScreenOff => "power_screen_off",
        });
        self.apply_failure(timeout, false)
    }

    fn window(&self, command: WindowCommand, timeout: Duration) -> Result<(), AndroidError> {
        self.record(match command {
            WindowCommand::Home => "window_home",
            WindowCommand::Back => "window_back",
            WindowCommand::Recents => "window_recents",
        });
        self.apply_failure(timeout, false)
    }

    fn shutdown(&self) -> Result<(), AndroidError> {
        self.online.store(false, Ordering::SeqCst);
        Ok(())
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}
