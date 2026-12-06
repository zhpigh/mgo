use std::{collections::BTreeMap, fmt};

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::phase1::{
    error::ContractError,
    identity::{CapabilityId, CapabilityRevision, EvidenceId, TimestampMs},
    version::SchemaVersion,
};

/// SHA-256 digest carried as 64 lowercase hexadecimal characters.
///
/// WP1 fixes the algorithm and representation but does not select a crypto
/// implementation for the daemon or claim authority.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Sha256([u8; 32]);

impl Sha256 {
    pub const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    pub fn from_hex(value: &str) -> Result<Self, String> {
        if value.len() != 64
            || !value
                .bytes()
                .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
        {
            return Err("SHA-256 must be 64 lowercase hexadecimal characters".to_string());
        }
        let mut bytes = [0_u8; 32];
        for (index, chunk) in value.as_bytes().as_chunks::<2>().0.iter().enumerate() {
            let high = hex_nibble(chunk[0]).ok_or_else(|| "invalid SHA-256 hex".to_string())?;
            let low = hex_nibble(chunk[1]).ok_or_else(|| "invalid SHA-256 hex".to_string())?;
            bytes[index] = (high << 4) | low;
        }
        Ok(Self(bytes))
    }

    pub fn to_hex(&self) -> String {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut output = String::with_capacity(64);
        for byte in self.0 {
            output.push(HEX[(byte >> 4) as usize] as char);
            output.push(HEX[(byte & 0x0f) as usize] as char);
        }
        output
    }
}

fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        _ => None,
    }
}

impl fmt::Display for Sha256 {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.to_hex())
    }
}

impl Serialize for Sha256 {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&self.to_hex())
    }
}

impl<'de> Deserialize<'de> for Sha256 {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        Self::from_hex(&value).map_err(serde::de::Error::custom)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE", deny_unknown_fields)]
pub enum EvidenceLevel {
    L0,
    L1,
    L2,
    L3,
    L4,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum EvidenceKind {
    OfficialSource,
    MockContract,
    NamedDevice,
    RecurringRegression,
    HostIntegration,
    Release,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EvidenceReference {
    pub evidence_id: EvidenceId,
    pub kind: EvidenceKind,
    pub source: String,
    pub source_version: String,
    pub observed_at: TimestampMs,
    pub hash: Sha256,
    pub interpretation: String,
}

impl EvidenceReference {
    pub fn validate(&self) -> Result<(), ContractError> {
        crate::phase1::bounds::text(&self.source, 1_024)?;
        crate::phase1::bounds::text(&self.source_version, 128)?;
        crate::phase1::bounds::text(
            &self.interpretation,
            crate::phase1::bounds::MAX_EVIDENCE_BYTES,
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VersionRange {
    pub minimum: String,
    pub maximum: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum CancellationSemantics {
    PreDispatchOnly,
    Cooperative,
    NativeConfirmed,
    Unsupported,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Confidence {
    High,
    Medium,
    Low,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Availability {
    Available,
    Unavailable,
    Unsupported,
    PermissionDenied,
    TransportDisconnected,
    Uncertain,
}

/// Per-device, per-operation capability record. Historical evidence is never
/// overwritten by a runtime availability demotion.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CapabilityRecord {
    pub capability_id: CapabilityId,
    pub operation: String,
    pub level: EvidenceLevel,
    pub action_schema: SchemaVersion,
    pub evidence: Vec<EvidenceReference>,
    pub device_os_backend_range: VersionRange,
    pub constraints: Vec<String>,
    pub required_permissions: Vec<String>,
    pub cancellation: CancellationSemantics,
    pub confidence: Confidence,
    pub availability: Availability,
}

impl CapabilityRecord {
    pub fn validate(&self) -> Result<(), ContractError> {
        crate::phase1::bounds::text(&self.operation, 256)?;
        crate::phase1::bounds::text(&self.device_os_backend_range.minimum, 256)?;
        if let Some(maximum) = &self.device_os_backend_range.maximum {
            crate::phase1::bounds::text(maximum, 256)?;
        }
        crate::phase1::bounds::collection(
            self.evidence.len(),
            crate::phase1::bounds::MAX_CAPABILITY_RECORDS,
        )?;
        crate::phase1::bounds::collection(
            self.constraints.len(),
            crate::phase1::bounds::MAX_COLLECTION_ITEMS,
        )?;
        crate::phase1::bounds::collection(
            self.required_permissions.len(),
            crate::phase1::bounds::MAX_COLLECTION_ITEMS,
        )?;
        for evidence in &self.evidence {
            evidence.validate()?;
        }
        for value in self.constraints.iter().chain(&self.required_permissions) {
            crate::phase1::bounds::text(value, 256)?;
        }
        Ok(())
    }

    pub fn absent(capability_id: CapabilityId, operation: impl Into<String>) -> Self {
        Self {
            capability_id,
            operation: operation.into(),
            level: EvidenceLevel::L0,
            action_schema: SchemaVersion::ACTION_V1,
            evidence: Vec::new(),
            device_os_backend_range: VersionRange {
                minimum: "unknown".to_string(),
                maximum: None,
            },
            constraints: vec!["No evidence-backed capability is advertised.".to_string()],
            required_permissions: Vec::new(),
            cancellation: CancellationSemantics::Unsupported,
            confidence: Confidence::Unknown,
            availability: Availability::Unsupported,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CapabilitySnapshot {
    pub device_id: crate::phase1::identity::DeviceId,
    pub session_id: crate::phase1::identity::SessionId,
    pub revision: CapabilityRevision,
    pub records: BTreeMap<String, CapabilityRecord>,
}

impl CapabilitySnapshot {
    pub fn validate(&self) -> Result<(), ContractError> {
        crate::phase1::bounds::collection(
            self.records.len(),
            crate::phase1::bounds::MAX_CAPABILITY_RECORDS,
        )?;
        for (operation, record) in &self.records {
            crate::phase1::bounds::text(operation, 256)?;
            record.validate()?;
            if operation != &record.operation {
                return Err(ContractError::InvalidRequest);
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum CapabilityChange {
    Advertised {
        capability_id: CapabilityId,
        record: CapabilityRecord,
    },
    Demoted {
        capability_id: CapabilityId,
        from: Availability,
        to: Availability,
        reason: String,
    },
    Withdrawn {
        capability_id: CapabilityId,
        reason: String,
    },
}

impl CapabilityChange {
    pub fn validate(&self) -> Result<(), ContractError> {
        match self {
            Self::Advertised {
                capability_id,
                record,
            } => {
                record.validate()?;
                if record.capability_id != *capability_id {
                    return Err(ContractError::InvalidRequest);
                }
            }
            Self::Demoted {
                capability_id,
                from,
                to,
                reason,
            } => {
                crate::phase1::bounds::text(reason, 1_024)?;
                if from == to {
                    return Err(ContractError::InvalidRequest);
                }
                let _ = capability_id;
            }
            Self::Withdrawn { reason, .. } => {
                crate::phase1::bounds::text(reason, 1_024)?;
            }
        }
        Ok(())
    }
}
