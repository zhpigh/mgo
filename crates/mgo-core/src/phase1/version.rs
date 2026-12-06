use serde::{Deserialize, Deserializer, Serialize};

use crate::phase1::error::ContractError;

/// Protocol semantic version. Major changes alter safety or closed taxonomy
/// semantics; minor changes are additive and negotiable within a declared window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProtocolVersion {
    pub major: u16,
    pub minor: u16,
}

impl ProtocolVersion {
    pub const fn new(major: u16, minor: u16) -> Self {
        Self { major, minor }
    }

    pub const CURRENT: Self = Self::new(1, 0);
}

/// Inclusive compatibility window. Both endpoints must have the same major.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct CompatibilityWindow {
    pub min: ProtocolVersion,
    pub max: ProtocolVersion,
}

impl<'de> Deserialize<'de> for CompatibilityWindow {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Representation {
            min: ProtocolVersion,
            max: ProtocolVersion,
        }
        let representation = Representation::deserialize(deserializer)?;
        Self::new(representation.min, representation.max).map_err(serde::de::Error::custom)
    }
}

impl CompatibilityWindow {
    pub fn new(min: ProtocolVersion, max: ProtocolVersion) -> Result<Self, ContractError> {
        if min.major != max.major || min > max {
            return Err(ContractError::IncompatibleVersion);
        }
        Ok(Self { min, max })
    }

    pub const CURRENT: Self = Self {
        min: ProtocolVersion::CURRENT,
        max: ProtocolVersion::CURRENT,
    };

    pub fn contains(self, version: ProtocolVersion) -> bool {
        self.min.major == version.major && version >= self.min && version <= self.max
    }

    /// Select the highest common version. There is no silent major downgrade.
    pub fn negotiate(
        client_window: Self,
        client_version: ProtocolVersion,
        server_window: Self,
        server_version: ProtocolVersion,
    ) -> Result<ProtocolVersion, ContractError> {
        if client_window.min.major != client_window.max.major
            || server_window.min.major != server_window.max.major
            || client_window.min.major != server_window.min.major
            || !client_window.contains(client_version)
            || !server_window.contains(server_version)
        {
            return Err(ContractError::IncompatibleVersion);
        }
        let min_minor = client_window.min.minor.max(server_window.min.minor);
        let max_minor = client_window.max.minor.min(server_window.max.minor);
        if min_minor > max_minor {
            return Err(ContractError::IncompatibleVersion);
        }
        Ok(ProtocolVersion::new(client_version.major, max_minor))
    }
}

/// Independent schema version for a closed payload family.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SchemaVersion {
    pub major: u16,
    pub minor: u16,
}

impl SchemaVersion {
    pub const fn new(major: u16, minor: u16) -> Self {
        Self { major, minor }
    }

    pub const PROTOCOL_V1: Self = Self::new(1, 0);
    pub const ACTION_V1: Self = Self::new(1, 0);
    pub const RESULT_V1: Self = Self::new(1, 0);
    pub const AUDIT_V1: Self = Self::new(1, 0);
    pub const FRAME_V1: Self = Self::new(1, 0);
    pub const UI_TREE_V1: Self = Self::new(1, 0);
    pub const TEST_VECTOR_V1: Self = Self::new(1, 0);
}
