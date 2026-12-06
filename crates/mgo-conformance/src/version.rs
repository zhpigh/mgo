use crate::model::ErrorCode;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProtocolVersion {
    pub major: u16,
    pub minor: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompatibilityWindow {
    pub min: ProtocolVersion,
    pub max: ProtocolVersion,
}

impl CompatibilityWindow {
    pub fn new(min: ProtocolVersion, max: ProtocolVersion) -> Result<Self, ErrorCode> {
        if min.major != max.major || min > max {
            return Err(ErrorCode::ProtocolVersionIncompatible);
        }
        Ok(Self { min, max })
    }

    pub fn contains(self, version: ProtocolVersion) -> bool {
        version.major == self.min.major && version >= self.min && version <= self.max
    }

    pub fn negotiate(
        client_window: Self,
        client_version: ProtocolVersion,
        server_window: Self,
        server_version: ProtocolVersion,
    ) -> Result<ProtocolVersion, ErrorCode> {
        if client_window.min.major != server_window.min.major
            || !client_window.contains(client_version)
            || !server_window.contains(server_version)
        {
            return Err(ErrorCode::ProtocolVersionIncompatible);
        }
        let min_minor = client_window.min.minor.max(server_window.min.minor);
        let max_minor = client_window.max.minor.min(server_window.max.minor);
        if min_minor > max_minor {
            return Err(ErrorCode::ProtocolVersionIncompatible);
        }
        Ok(ProtocolVersion {
            major: client_version.major,
            minor: max_minor,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CapabilitySnapshot {
    pub revision: u64,
    pub advertised: BTreeSet<String>,
    pub available: BTreeSet<String>,
}

impl CapabilitySnapshot {
    pub fn validate_required(
        &self,
        peer: &Self,
        required: &BTreeSet<String>,
    ) -> Result<(), ErrorCode> {
        if self.revision != peer.revision
            || !required.is_subset(&self.advertised)
            || !required.is_subset(&peer.advertised)
            || !required.is_subset(&self.available)
            || !required.is_subset(&peer.available)
        {
            return Err(ErrorCode::CapabilityUnavailable);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn negotiation_uses_highest_common_minor_inclusive() {
        let client = CompatibilityWindow::new(
            ProtocolVersion { major: 1, minor: 0 },
            ProtocolVersion { major: 1, minor: 4 },
        )
        .unwrap();
        let server = CompatibilityWindow::new(
            ProtocolVersion { major: 1, minor: 2 },
            ProtocolVersion { major: 1, minor: 3 },
        )
        .unwrap();
        assert_eq!(
            CompatibilityWindow::negotiate(
                client,
                ProtocolVersion { major: 1, minor: 2 },
                server,
                ProtocolVersion { major: 1, minor: 3 },
            )
            .unwrap(),
            ProtocolVersion { major: 1, minor: 3 }
        );
    }

    #[test]
    fn capability_disagreement_fails_closed() {
        let required = ["tap".to_string()].into_iter().collect();
        let a = CapabilitySnapshot {
            revision: 1,
            advertised: ["tap".to_string()].into_iter().collect(),
            available: ["tap".to_string()].into_iter().collect(),
        };
        let b = CapabilitySnapshot {
            revision: 2,
            advertised: ["tap".to_string()].into_iter().collect(),
            available: ["tap".to_string()].into_iter().collect(),
        };
        assert_eq!(
            a.validate_required(&b, &required),
            Err(ErrorCode::CapabilityUnavailable)
        );
    }
}
