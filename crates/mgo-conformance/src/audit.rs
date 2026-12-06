use crate::model::{DeploymentMode, Direction, ErrorCode, OperationOutcome, OperationState};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditSinkState {
    Available,
    Backpressured,
    Unavailable,
    Corrupt,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FenceJournalState {
    Available,
    NearCapacity,
    Full,
    Unavailable,
    Corrupt,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuditHealth {
    pub main_sink: AuditSinkState,
    pub fence_journal: FenceJournalState,
    pub normal_mutation_admission: bool,
    pub emergency_fence_available: bool,
}

impl Default for AuditHealth {
    fn default() -> Self {
        Self {
            main_sink: AuditSinkState::Available,
            fence_journal: FenceJournalState::Available,
            normal_mutation_admission: true,
            emergency_fence_available: true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditAdmission {
    Allowed,
    Denied,
    FenceJournalOnly,
}

/// Exact WP1 fail-closed admission policy.
pub fn audit_admission(
    mutating: bool,
    emergency_fence_or_takeover: bool,
    health: AuditHealth,
) -> AuditAdmission {
    let journal_available = matches!(
        health.fence_journal,
        FenceJournalState::Available | FenceJournalState::NearCapacity
    );
    if emergency_fence_or_takeover {
        if !journal_available || !health.emergency_fence_available {
            AuditAdmission::Denied
        } else if matches!(health.main_sink, AuditSinkState::Available) {
            AuditAdmission::Allowed
        } else {
            AuditAdmission::FenceJournalOnly
        }
    } else if mutating
        && (!health.normal_mutation_admission
            || !matches!(health.main_sink, AuditSinkState::Available))
    {
        AuditAdmission::Denied
    } else {
        AuditAdmission::Allowed
    }
}

/// Four-way remote attribution required for phone-to-computer operations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuditAttribution {
    pub local_actor_id: Option<String>,
    pub phone_actor_id: Option<String>,
    pub phone_app_id: Option<String>,
    pub paired_computer_id: Option<String>,
    pub remote_principal_id: Option<String>,
    pub human_actor_id: Option<String>,
    pub human_confirmation_id: Option<String>,
}

impl AuditAttribution {
    pub fn local(actor_id: &str) -> Self {
        Self {
            local_actor_id: Some(actor_id.to_string()),
            phone_actor_id: None,
            phone_app_id: None,
            paired_computer_id: None,
            remote_principal_id: None,
            human_actor_id: None,
            human_confirmation_id: None,
        }
    }

    pub fn remote(
        phone_actor_id: &str,
        phone_app_id: &str,
        paired_computer_id: &str,
        remote_principal_id: &str,
    ) -> Self {
        Self {
            local_actor_id: None,
            phone_actor_id: Some(phone_actor_id.to_string()),
            phone_app_id: Some(phone_app_id.to_string()),
            paired_computer_id: Some(paired_computer_id.to_string()),
            remote_principal_id: Some(remote_principal_id.to_string()),
            human_actor_id: None,
            human_confirmation_id: None,
        }
    }

    pub fn with_human(mut self, human_actor_id: &str) -> Self {
        self.human_actor_id = Some(human_actor_id.to_string());
        self.human_confirmation_id = Some(format!("confirmation:{human_actor_id}"));
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum RecoveryDecision {
    FencedPendingReconciliation,
    RediscoveryRequired,
    ClaimRevalidationRequired,
    BackendReopenRequired,
    Ready,
    ControlDisabled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum AuditEvent {
    OperationAdmitted {
        operation_id: String,
        action_kind: String,
        sensitive: bool,
    },
    OperationDispatched {
        operation_id: String,
    },
    OperationResult {
        operation_id: String,
        state: OperationState,
        outcome: OperationOutcome,
        error: Option<ErrorCode>,
    },
    FenceAdvanced {
        previous_fence_epoch: u64,
        fence_epoch: u64,
        journaled: bool,
    },
    PairingRevoked {
        pairing_id: String,
    },
    CapabilityDemoted {
        capability_id: String,
        historical_evidence_retained: bool,
    },
    HeldInputCleanup {
        cleanup: crate::model::HeldInputCleanup,
        capability_degraded: bool,
    },
    AuthorityTransfer {
        transfer_id: String,
        phase: String,
        owner: String,
    },
    BackendRestart {
        backend_instance_id: String,
    },
    RecoveryDecision {
        decision: RecoveryDecision,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuditRecord {
    pub schema: String,
    pub event_id: String,
    pub sequence: u64,
    pub occurred_at: u64,
    pub fixture_id: String,
    pub mode: DeploymentMode,
    pub direction: Direction,
    pub attribution: AuditAttribution,
    pub event: AuditEvent,
}

impl AuditRecord {
    pub fn validate(&self) -> Result<(), ErrorCode> {
        if self.schema != "mgo.audit.v1"
            || self.event_id.is_empty()
            || self.sequence == 0
            || self.fixture_id.is_empty()
        {
            return Err(ErrorCode::InvalidRequest);
        }
        if self.direction == Direction::ConnectedComputer {
            let required = [
                self.attribution.human_actor_id.as_deref(),
                self.attribution.human_confirmation_id.as_deref(),
                self.attribution.remote_principal_id.as_deref(),
                self.attribution.phone_actor_id.as_deref(),
                self.attribution.phone_app_id.as_deref(),
                self.attribution.paired_computer_id.as_deref(),
            ];
            if required.iter().any(|value| value.is_none_or(str::is_empty)) {
                return Err(ErrorCode::InvalidRequest);
            }
            let mut distinct = BTreeSet::new();
            if !required.iter().all(|value| distinct.insert(*value)) {
                return Err(ErrorCode::InvalidRequest);
            }
        }
        if self.direction != Direction::ConnectedComputer
            && self.attribution.local_actor_id.is_none()
        {
            return Err(ErrorCode::InvalidRequest);
        }
        if let AuditEvent::FenceAdvanced {
            previous_fence_epoch,
            fence_epoch,
            journaled,
        } = &self.event
        {
            if previous_fence_epoch >= fence_epoch || !journaled {
                return Err(ErrorCode::StaleFence);
            }
        }
        if let AuditEvent::CapabilityDemoted {
            historical_evidence_retained,
            ..
        } = &self.event
        {
            if !historical_evidence_retained {
                return Err(ErrorCode::InvalidRequest);
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppendOnlyAuditSink {
    pub records: Vec<AuditRecord>,
    pub corrupt: bool,
}

impl AppendOnlyAuditSink {
    pub fn new() -> Self {
        Self {
            records: Vec::new(),
            corrupt: false,
        }
    }

    pub fn append(&mut self, record: AuditRecord) -> Result<(), ErrorCode> {
        if self.corrupt {
            return Err(ErrorCode::AuditUnavailable);
        }
        record.validate()?;
        if self
            .records
            .last()
            .is_some_and(|previous| previous.sequence >= record.sequence)
        {
            return Err(ErrorCode::InvalidRequest);
        }
        self.records.push(record);
        Ok(())
    }

    pub fn contains_sensitive_marker(&self) -> bool {
        let forbidden = [
            "password",
            "secret",
            "credential_proof",
            "raw_text",
            "clipboard",
            "frame_bytes",
        ];
        self.records.iter().any(|record| {
            let serialized = serde_json::to_string(record).unwrap_or_default();
            forbidden
                .iter()
                .any(|marker| serialized.to_ascii_lowercase().contains(marker))
        })
    }

    pub fn event_ids(&self) -> BTreeSet<String> {
        self.records
            .iter()
            .map(|record| record.event_id.clone())
            .collect()
    }
}

impl Default for AppendOnlyAuditSink {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normal_mutation_requires_main_sink() {
        let health = AuditHealth {
            main_sink: AuditSinkState::Unavailable,
            ..AuditHealth::default()
        };
        assert_eq!(audit_admission(true, false, health), AuditAdmission::Denied);
    }

    #[test]
    fn emergency_fence_can_use_reserved_journal_only() {
        let health = AuditHealth {
            main_sink: AuditSinkState::Unavailable,
            ..AuditHealth::default()
        };
        assert_eq!(
            audit_admission(true, true, health),
            AuditAdmission::FenceJournalOnly
        );
    }
}
