use mgo_core::phase1::version::ProtocolVersion;

/// Embedded SDK/API, Skill, and on-device Harness all cross the same versioned
/// authority seam. Guidance is matched to the negotiated runtime version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionedGuidance {
    pub runtime_version: ProtocolVersion,
    pub sdk_api_version: ProtocolVersion,
    pub skill_version: ProtocolVersion,
    pub harness_version: ProtocolVersion,
    pub guidance_revision: String,
}

impl VersionedGuidance {
    pub fn is_compatible(&self, negotiated: ProtocolVersion) -> bool {
        self.runtime_version == negotiated
            && self.sdk_api_version == negotiated
            && self.skill_version == negotiated
            && self.harness_version == negotiated
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmbeddedSurface {
    SdkApi,
    Skill,
    OnDeviceHarness,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HarnessSeam {
    pub surface: EmbeddedSurface,
    pub guidance: VersionedGuidance,
}

impl HarnessSeam {
    pub fn validate(&self, negotiated: ProtocolVersion) -> Result<(), &'static str> {
        if self.guidance.is_compatible(negotiated) {
            Ok(())
        } else {
            Err("version_mismatch")
        }
    }
}

pub const PHASE1_EMBEDDED_GUIDANCE: &str = "Use authority-bound operations, current sessions, expiring human approval, deadlines, and explicit cancellation; never approve yourself or bypass the host shell.";
