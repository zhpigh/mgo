//! Shared UI-facing state and mock transport seam for desktop shell experiments.
//!
//! This crate deliberately contains no media, device, native API, or network implementation.
//! Both candidate shells use the same in-memory mock so their UI differs only by framework.

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub platform: String,
    pub detail: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct DesktopSnapshot {
    pub devices: Vec<Device>,
    pub selected_device_id: Option<String>,
    pub connection_status: String,
    pub mirror_status: String,
}

pub trait DesktopTransport {
    fn snapshot(&self) -> DesktopSnapshot;
    fn select_device(&mut self, id: &str) -> Result<DesktopSnapshot, String>;
}

/// Deterministic placeholder data; it does not discover or contact devices.
#[derive(Clone, Debug)]
pub struct MockTransport {
    snapshot: DesktopSnapshot,
}

impl Default for MockTransport {
    fn default() -> Self {
        Self {
            snapshot: DesktopSnapshot {
                devices: vec![
                    Device {
                        id: "phone-01".into(),
                        name: "iPhone 15 Pro".into(),
                        platform: "iOS · mock".into(),
                        detail: "Ready for a future transport".into(),
                    },
                    Device {
                        id: "phone-02".into(),
                        name: "Pixel 8".into(),
                        platform: "Android · mock".into(),
                        detail: "Ready for a future transport".into(),
                    },
                    Device {
                        id: "phone-03".into(),
                        name: "iPhone 13".into(),
                        platform: "iOS · mock".into(),
                        detail: "Offline · mock state".into(),
                    },
                ],
                selected_device_id: Some("phone-01".into()),
                connection_status: "Mock transport · not connected to a device".into(),
                mirror_status: "Mirror preview placeholder — no video or device mirroring".into(),
            },
        }
    }
}

impl DesktopTransport for MockTransport {
    fn snapshot(&self) -> DesktopSnapshot {
        self.snapshot.clone()
    }

    fn select_device(&mut self, id: &str) -> Result<DesktopSnapshot, String> {
        if !self.snapshot.devices.iter().any(|device| device.id == id) {
            return Err(format!("unknown mock device: {id}"));
        }
        self.snapshot.selected_device_id = Some(id.to_owned());
        Ok(self.snapshot())
    }
}

#[cfg(test)]
mod tests {
    use super::{DesktopTransport, MockTransport};

    #[test]
    fn both_shells_start_from_the_same_mock_snapshot() {
        let transport = MockTransport::default();
        let snapshot = transport.snapshot();
        assert_eq!(snapshot.devices.len(), 3);
        assert_eq!(snapshot.selected_device_id.as_deref(), Some("phone-01"));
        assert!(snapshot.connection_status.contains("not connected"));
        assert!(snapshot.mirror_status.contains("no video"));
    }

    #[test]
    fn selecting_unknown_device_fails_without_mutation() {
        let mut transport = MockTransport::default();
        let before = transport.snapshot();
        assert!(transport.select_device("unknown").is_err());
        assert_eq!(transport.snapshot(), before);
    }
}
