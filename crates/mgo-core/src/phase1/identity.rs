use serde::{Deserialize, Deserializer, Serialize};
use std::{fmt, marker::PhantomData, str::FromStr};

use crate::phase1::capability::EvidenceReference;
use crate::phase1::error::ContractError;

/// Validate an opaque identifier without assigning meaning to its contents.
fn validate_opaque_id(value: &str) -> Result<(), ContractError> {
    if value.is_empty() || value.len() > 128 {
        return Err(ContractError::InvalidId);
    }
    if !value
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b':'))
    {
        return Err(ContractError::InvalidId);
    }
    Ok(())
}

macro_rules! opaque_id {
    ($name:ident, $doc:literal) => {
        #[doc = $doc]
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
        #[serde(transparent)]
        pub struct $name(String);

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
            where
                D: Deserializer<'de>,
            {
                let value = String::deserialize(deserializer)?;
                Self::new(value).map_err(serde::de::Error::custom)
            }
        }

        impl $name {
            pub fn new(value: impl Into<String>) -> Result<Self, ContractError> {
                let value = value.into();
                validate_opaque_id(&value)?;
                Ok(Self(value))
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl AsRef<str> for $name {
            fn as_ref(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str(&self.0)
            }
        }

        impl FromStr for $name {
            type Err = ContractError;

            fn from_str(value: &str) -> Result<Self, Self::Err> {
                Self::new(value)
            }
        }
    };
}

opaque_id!(
    DeviceId,
    "Stable connected-phone identity issued or mapped by the Host Claim Authority."
);
opaque_id!(TargetId, "Opaque logical control target identity.");
opaque_id!(PeerId, "Opaque authenticated peer identity.");
opaque_id!(PairingId, "Opaque pairing authority identity.");
opaque_id!(
    RemotePrincipalId,
    "Opaque authenticated remote principal identity."
);
opaque_id!(AppId, "Opaque application identity on a target.");
opaque_id!(SurfaceId, "Opaque application surface identity.");
opaque_id!(
    TargetLineageId,
    "Stable identity lineage across authority transfer."
);
opaque_id!(TransferId, "Opaque authority-transfer identity.");
opaque_id!(
    OperationLineageId,
    "Stable operation lineage across authority transfer."
);
opaque_id!(
    IdempotencyAliasId,
    "Opaque authenticated retained-key alias identity during authority transfer."
);
opaque_id!(BootId, "Opaque daemon boot identity.");
opaque_id!(
    BackendInstanceId,
    "Opaque backend/helper instance identity; a restart always creates a new value."
);
opaque_id!(
    DaemonInstanceId,
    "Opaque per-user daemon instance identity."
);
opaque_id!(SessionId, "Opaque authoritative DeviceSession identity.");
opaque_id!(ClaimId, "Opaque host claim identity.");
opaque_id!(LeaseId, "Opaque controller lease identity.");
opaque_id!(ActorId, "Authenticated actor principal identity.");
opaque_id!(OsUserId, "Authenticated local OS user identity.");
opaque_id!(
    OsSessionId,
    "Authenticated local OS login-session identity."
);
opaque_id!(StreamId, "Opaque frame-stream identity.");
opaque_id!(SubscriptionId, "Opaque frame subscription identity.");
opaque_id!(TreeId, "Opaque UI-tree snapshot identity.");
opaque_id!(
    NodeId,
    "Opaque UI-node identity scoped to one tree revision."
);
opaque_id!(
    CredentialId,
    "Non-secret human takeover credential identifier safe for audit."
);
opaque_id!(GrantId, "Opaque HumanActionGrant identifier.");
opaque_id!(RequestId, "Client request identity for wire correlation.");
opaque_id!(
    CorrelationId,
    "Client correlation identity spanning related requests."
);
opaque_id!(CancellationTokenId, "Opaque cancellation token identity.");
opaque_id!(CapabilityId, "Stable per-operation capability identifier.");
opaque_id!(EvidenceId, "Opaque evidence reference identifier.");
opaque_id!(AuditEventId, "Opaque append-only audit event identifier.");
opaque_id!(
    SurfaceTokenId,
    "Opaque presentation surface ownership token."
);
opaque_id!(
    IdempotencyKey,
    "Client-supplied key scoped by the authority to (authority_scope, target_id, actor_id)."
);

/// Client-generated operation identifier in canonical UUID-shaped
/// 8-4-4-4-12 hexadecimal form. WP1 validates shape and hexadecimal content;
/// any stronger UUID version/variant policy is a separately versioned admission
/// choice and must not silently reject otherwise valid retained keys.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct OperationId(String);

impl<'de> Deserialize<'de> for OperationId {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        Self::new(value).map_err(serde::de::Error::custom)
    }
}

impl OperationId {
    pub fn new(value: impl Into<String>) -> Result<Self, ContractError> {
        let value = value.into();
        let bytes = value.as_bytes();
        if bytes.len() != 36
            || !bytes.iter().enumerate().all(|(index, byte)| {
                matches!(index, 8 | 13 | 18 | 23) == (*byte == b'-')
                    && (index == 8
                        || index == 13
                        || index == 18
                        || index == 23
                        || byte.is_ascii_hexdigit())
            })
        {
            return Err(ContractError::InvalidId);
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for OperationId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for OperationId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl FromStr for OperationId {
    type Err = ContractError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::new(value)
    }
}

/// One-time broker nonce. The nonce is an identifier, not signature material.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct Nonce(String);

impl<'de> Deserialize<'de> for Nonce {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        Self::new(value).map_err(serde::de::Error::custom)
    }
}

impl Nonce {
    pub fn new(value: impl Into<String>) -> Result<Self, ContractError> {
        let value = value.into();
        if !(16..=128).contains(&value.len()) {
            return Err(ContractError::InvalidId);
        }
        validate_opaque_id(&value)?;
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

macro_rules! monotonic {
    ($name:ident, $marker:ident, $doc:literal) => {
        #[doc = $doc]
        #[derive(
            Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
        )]
        #[serde(transparent)]
        pub struct $name {
            value: u64,
            #[serde(skip)]
            marker: PhantomData<$marker>,
        }

        impl $name {
            pub const fn new(value: u64) -> Self {
                Self {
                    value,
                    marker: PhantomData,
                }
            }

            pub const fn get(self) -> u64 {
                self.value
            }

            pub fn next(self) -> Result<Self, ContractError> {
                self.value
                    .checked_add(1)
                    .map(Self::new)
                    .ok_or(ContractError::MonotonicOverflow)
            }
        }
    };
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ClaimEpochMarker;
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SessionGenerationMarker;
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FenceEpochMarker;
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TransportGenerationMarker;
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DiscoveryRevisionMarker;
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct UiRevisionMarker;
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct UiGenerationMarker;
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TransformGenerationMarker;
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct EventSequenceMarker;
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CapabilityRevisionMarker;

monotonic!(ClaimEpoch, ClaimEpochMarker, "Monotonic host claim epoch.");
monotonic!(
    SessionGeneration,
    SessionGenerationMarker,
    "Monotonic session generation within a daemon boot."
);
monotonic!(
    FenceEpoch,
    FenceEpochMarker,
    "Monotonic per-device fence epoch."
);
monotonic!(
    TransportGeneration,
    TransportGenerationMarker,
    "Monotonic connection/transport generation; hotplug always invalidates it."
);
monotonic!(
    DiscoveryRevision,
    DiscoveryRevisionMarker,
    "Monotonically increasing per-daemon discovery revision."
);
monotonic!(UiRevision, UiRevisionMarker, "Monotonic UI-tree revision.");
monotonic!(
    UiGeneration,
    UiGenerationMarker,
    "Monotonic backend UI generation; changes invalidate semantic references."
);
monotonic!(
    TransformGeneration,
    TransformGenerationMarker,
    "Monotonic display/coordinate transform generation."
);
monotonic!(
    EventSequence,
    EventSequenceMarker,
    "Monotonic event sequence."
);
monotonic!(
    CapabilityRevision,
    CapabilityRevisionMarker,
    "Monotonic capability snapshot revision."
);

/// Milliseconds on the Unix epoch clock. Used for evidence and audit timestamps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TimestampMs(pub u64);

/// Milliseconds on a named monotonic clock. The clock identity must be checked
/// before comparing deadlines or lease expiries across processes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct MonotonicMillis(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum IdentityConfidence {
    Verified,
    Provisional,
    Uncertain,
    Replaced,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum DiscoveryEventType {
    DeviceDiscovered,
    DeviceChanged,
    DeviceUnavailable,
    DeviceRemoved,
    IdentityChanged,
    IdentityUncertain,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiscoveryEvent {
    pub event_id: AuditEventId,
    pub device_id: DeviceId,
    pub event_type: DiscoveryEventType,
    pub source: String,
    pub observed_at: TimestampMs,
    pub discovery_revision: DiscoveryRevision,
    pub transport_generation: TransportGeneration,
    pub identity_confidence: IdentityConfidence,
    pub replaced_device_id: Option<DeviceId>,
    /// Redacted evidence references only; never raw serials or account data.
    pub evidence: Vec<EvidenceReference>,
}

impl DiscoveryEvent {
    pub fn validate(&self) -> Result<(), ContractError> {
        crate::phase1::bounds::text(&self.source, 256)?;
        crate::phase1::bounds::collection(
            self.evidence.len(),
            crate::phase1::bounds::MAX_COLLECTION_ITEMS,
        )?;
        for evidence in &self.evidence {
            evidence.validate()?;
        }
        if self.replaced_device_id.as_ref() == Some(&self.device_id) {
            return Err(ContractError::InvalidRequest);
        }
        Ok(())
    }
}
