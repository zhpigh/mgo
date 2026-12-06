//! Model-neutral target, deployment, and authority identity contract.
//!
//! `DeviceId` remains the stable identity of a connected phone. `TargetId`
//! generalizes control across desktop applications, connected phones, and an
//! embedded phone's own application surface without changing that meaning.

use serde::{Deserialize, Serialize};

use crate::phase1::{
    error::ContractError,
    identity::{
        AppId, DeviceId, PairingId, PeerId, RemotePrincipalId, SessionGeneration, SurfaceId,
        TargetId,
    },
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum DeploymentMode {
    DesktopInstallation,
    MobileEmbedded,
}

impl DeploymentMode {
    pub const ALL: [Self; 2] = [Self::DesktopInstallation, Self::MobileEmbedded];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum ControlDirection {
    LocalDesktop,
    ConnectedPhone,
    LocalPhone,
    ConnectedComputer,
}

impl ControlDirection {
    pub const ALL: [Self; 4] = [
        Self::LocalDesktop,
        Self::ConnectedPhone,
        Self::LocalPhone,
        Self::ConnectedComputer,
    ];

    pub const fn deployment_mode(self) -> DeploymentMode {
        match self {
            Self::LocalDesktop | Self::ConnectedPhone => DeploymentMode::DesktopInstallation,
            Self::LocalPhone | Self::ConnectedComputer => DeploymentMode::MobileEmbedded,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum TargetKind {
    DesktopApp,
    ConnectedPhone,
    PhoneAppSurface,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuthorityScope {
    /// Stable target lineage; it is not replaced by an authority transfer.
    pub target_lineage_id: crate::phase1::identity::TargetLineageId,
    /// Current logical target identity.
    pub target_id: TargetId,
    pub target_kind: TargetKind,
    pub deployment_mode: DeploymentMode,
    pub control_direction: ControlDirection,
    /// Retained connected-phone identity. Present exactly for `connected_phone`.
    pub device_id: Option<DeviceId>,
    /// Local app identity for desktop and phone-app-surface targets.
    pub app_id: Option<AppId>,
    /// Embedded phone application surface identity.
    pub surface_id: Option<SurfaceId>,
    /// Optional authenticated peer that originated this operation.
    pub origin_peer_id: Option<PeerId>,
    /// Pairing that authenticated a remote origin.
    pub pairing_id: Option<PairingId>,
    /// Principal authenticated by the paired runtime.
    pub remote_principal_id: Option<RemotePrincipalId>,
    /// Remote session generation; reconnect always changes this value.
    pub remote_session_generation: Option<SessionGeneration>,
}

impl AuthorityScope {
    pub fn validate(&self) -> Result<(), ContractError> {
        let expected_kind = match self.control_direction {
            ControlDirection::LocalDesktop | ControlDirection::ConnectedComputer => {
                TargetKind::DesktopApp
            }
            ControlDirection::ConnectedPhone => TargetKind::ConnectedPhone,
            ControlDirection::LocalPhone => TargetKind::PhoneAppSurface,
        };
        if self.target_kind != expected_kind
            || self.deployment_mode != self.control_direction.deployment_mode()
        {
            return Err(ContractError::InvalidScope);
        }
        let remote_identity_present = self.origin_peer_id.is_some()
            && self.pairing_id.is_some()
            && self.remote_principal_id.is_some();
        let remote_identity_absent = self.origin_peer_id.is_none()
            && self.pairing_id.is_none()
            && self.remote_principal_id.is_none();
        if (!remote_identity_present && !remote_identity_absent)
            || (self.remote_session_generation.is_some() && !remote_identity_present)
        {
            return Err(ContractError::InvalidScope);
        }
        match self.target_kind {
            TargetKind::ConnectedPhone => {
                if self.device_id.is_none() || self.app_id.is_some() || self.surface_id.is_some() {
                    return Err(ContractError::InvalidScope);
                }
            }
            TargetKind::DesktopApp => {
                if self.device_id.is_some() || self.app_id.is_none() || self.surface_id.is_some() {
                    return Err(ContractError::InvalidScope);
                }
            }
            TargetKind::PhoneAppSurface => {
                if self.device_id.is_some() || self.app_id.is_none() || self.surface_id.is_none() {
                    return Err(ContractError::InvalidScope);
                }
            }
        }
        Ok(())
    }

    pub fn local_desktop(
        target_lineage_id: crate::phase1::identity::TargetLineageId,
        target_id: TargetId,
        app_id: AppId,
    ) -> Self {
        Self {
            target_lineage_id,
            target_id,
            target_kind: TargetKind::DesktopApp,
            deployment_mode: DeploymentMode::DesktopInstallation,
            control_direction: ControlDirection::LocalDesktop,
            device_id: None,
            app_id: Some(app_id),
            surface_id: None,
            origin_peer_id: None,
            pairing_id: None,
            remote_principal_id: None,
            remote_session_generation: None,
        }
    }
}
