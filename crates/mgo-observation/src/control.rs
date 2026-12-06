use std::collections::VecDeque;

use mgo_core::phase1::{
    audit::AuditRecord,
    identity::{FenceEpoch, OperationId, TimestampMs},
};
use serde::{Deserialize, Serialize};

use crate::error::{ObservationError, ObservationResult};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum ControlClass {
    Control,
    Heartbeat,
    Audit,
    Fence,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlSignal {
    Control {
        operation_id: OperationId,
        at: TimestampMs,
    },
    Heartbeat {
        at: TimestampMs,
    },
    Audit {
        record: Box<AuditRecord>,
    },
    Fence {
        fence_epoch: FenceEpoch,
        at: TimestampMs,
    },
}

impl ControlSignal {
    pub fn class(&self) -> ControlClass {
        match self {
            Self::Control { .. } => ControlClass::Control,
            Self::Heartbeat { .. } => ControlClass::Heartbeat,
            Self::Audit { .. } => ControlClass::Audit,
            Self::Fence { .. } => ControlClass::Fence,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum EnqueueOutcome {
    Accepted,
    Coalesced,
    QueueFull,
    Rejected,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ControlLaneConfig {
    pub maximum_control: usize,
    pub maximum_heartbeat: usize,
    pub maximum_audit: usize,
    pub maximum_fence: usize,
}

impl Default for ControlLaneConfig {
    fn default() -> Self {
        Self {
            maximum_control: 16,
            maximum_heartbeat: 1,
            maximum_audit: 16,
            maximum_fence: 4,
        }
    }
}

impl ControlLaneConfig {
    pub fn validate(&self) -> ObservationResult<()> {
        if self.maximum_control == 0
            || self.maximum_heartbeat == 0
            || self.maximum_audit == 0
            || self.maximum_fence == 0
        {
            Err(ObservationError::InvalidRequest)
        } else {
            Ok(())
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ControlLaneSnapshot {
    pub queued_control: usize,
    pub queued_heartbeat: usize,
    pub queued_audit: usize,
    pub queued_fence: usize,
    pub rejected_control: u64,
    pub rejected_heartbeat: u64,
    pub rejected_audit: u64,
    pub rejected_fence: u64,
    pub coalesced_heartbeats: u64,
}

/// Reserved, bounded control queues with no shared capacity with frame/tree
/// observation. A stalled media consumer therefore cannot block heartbeat,
/// control, audit admission or fencing.
#[derive(Debug, Clone)]
pub struct ControlLane {
    config: ControlLaneConfig,
    control: VecDeque<ControlSignal>,
    heartbeat: VecDeque<ControlSignal>,
    audit: VecDeque<ControlSignal>,
    fence: VecDeque<ControlSignal>,
    rejected_control: u64,
    rejected_heartbeat: u64,
    rejected_audit: u64,
    rejected_fence: u64,
    coalesced_heartbeats: u64,
}

impl Default for ControlLane {
    fn default() -> Self {
        Self::with_config(ControlLaneConfig::default())
    }
}

impl ControlLane {
    pub fn with_config(config: ControlLaneConfig) -> Self {
        Self {
            config,
            control: VecDeque::new(),
            heartbeat: VecDeque::new(),
            audit: VecDeque::new(),
            fence: VecDeque::new(),
            rejected_control: 0,
            rejected_heartbeat: 0,
            rejected_audit: 0,
            rejected_fence: 0,
            coalesced_heartbeats: 0,
        }
    }

    pub fn enqueue(&mut self, signal: ControlSignal) -> ObservationResult<EnqueueOutcome> {
        self.config.validate()?;
        if let ControlSignal::Audit { record } = &signal {
            record
                .as_ref()
                .validate()
                .map_err(|_| ObservationError::InvalidRequest)?;
        }
        let queue = match signal.class() {
            ControlClass::Control => &mut self.control,
            ControlClass::Heartbeat => &mut self.heartbeat,
            ControlClass::Audit => &mut self.audit,
            ControlClass::Fence => &mut self.fence,
        };
        if signal.class() == ControlClass::Heartbeat && !queue.is_empty() {
            queue.pop_front();
            queue.push_back(signal);
            self.coalesced_heartbeats = self.coalesced_heartbeats.saturating_add(1);
            return Ok(EnqueueOutcome::Coalesced);
        }
        let capacity = match signal.class() {
            ControlClass::Control => self.config.maximum_control,
            ControlClass::Heartbeat => self.config.maximum_heartbeat,
            ControlClass::Audit => self.config.maximum_audit,
            ControlClass::Fence => self.config.maximum_fence,
        };
        if queue.len() >= capacity {
            match signal.class() {
                ControlClass::Control => {
                    self.rejected_control = self.rejected_control.saturating_add(1)
                }
                ControlClass::Heartbeat => {
                    self.rejected_heartbeat = self.rejected_heartbeat.saturating_add(1)
                }
                ControlClass::Audit => self.rejected_audit = self.rejected_audit.saturating_add(1),
                ControlClass::Fence => self.rejected_fence = self.rejected_fence.saturating_add(1),
            }
            return Ok(EnqueueOutcome::QueueFull);
        }
        queue.push_back(signal);
        Ok(EnqueueOutcome::Accepted)
    }

    /// Strict priority: fence, control, heartbeat, audit. Audit uses the
    /// lowest service priority but retains its own reserved capacity.
    pub fn pop_next(&mut self) -> Option<ControlSignal> {
        self.fence
            .pop_front()
            .or_else(|| self.control.pop_front())
            .or_else(|| self.heartbeat.pop_front())
            .or_else(|| self.audit.pop_front())
    }

    pub fn snapshot(&self) -> ControlLaneSnapshot {
        ControlLaneSnapshot {
            queued_control: self.control.len(),
            queued_heartbeat: self.heartbeat.len(),
            queued_audit: self.audit.len(),
            queued_fence: self.fence.len(),
            rejected_control: self.rejected_control,
            rejected_heartbeat: self.rejected_heartbeat,
            rejected_audit: self.rejected_audit,
            rejected_fence: self.rejected_fence,
            coalesced_heartbeats: self.coalesced_heartbeats,
        }
    }

    pub fn clear(&mut self) {
        self.control.clear();
        self.heartbeat.clear();
        self.audit.clear();
        self.fence.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mgo_core::phase1::{
        audit::{AuditActor, AuditEvent},
        human::ActorClass,
        identity::{AuditEventId, BackendInstanceId, EventSequence},
        version::SchemaVersion,
    };

    fn operation_id() -> OperationId {
        OperationId::new("00000000-0000-0000-0000-000000000002").unwrap()
    }

    fn control(at: u64) -> ControlSignal {
        ControlSignal::Control {
            operation_id: operation_id(),
            at: TimestampMs(at),
        }
    }

    fn heartbeat(at: u64) -> ControlSignal {
        ControlSignal::Heartbeat {
            at: TimestampMs(at),
        }
    }

    fn fence(fence_epoch: u64, at: u64) -> ControlSignal {
        ControlSignal::Fence {
            fence_epoch: FenceEpoch::new(fence_epoch),
            at: TimestampMs(at),
        }
    }

    fn valid_audit() -> AuditRecord {
        AuditRecord {
            schema_version: SchemaVersion::AUDIT_V1,
            event_id: AuditEventId::new("audit-event-control").unwrap(),
            sequence: EventSequence::new(1),
            occurred_at: TimestampMs(100),
            actor: AuditActor {
                actor_id: None,
                actor_class: ActorClass::AiOrUntrustedSameUser,
            },
            device_id: None,
            session_id: None,
            claim_id: None,
            claim_epoch: None,
            fence_epoch: None,
            operation_id: None,
            target_id: None,
            target_lineage_id: None,
            authority_scope: None,
            pairing_id: None,
            origin_peer_id: None,
            remote_principal_id: None,
            phone_app_id: None,
            paired_computer_peer_id: None,
            phone_app_runtime_evidence: None,
            human_confirmation: None,
            request_id: None,
            correlation_id: None,
            event: AuditEvent::BackendRestart {
                backend_instance_id: BackendInstanceId::new("backend-control").unwrap(),
            },
        }
    }

    fn audit_signal(record: AuditRecord) -> ControlSignal {
        ControlSignal::Audit {
            record: Box::new(record),
        }
    }

    fn config() -> ControlLaneConfig {
        ControlLaneConfig {
            maximum_control: 2,
            maximum_heartbeat: 1,
            maximum_audit: 1,
            maximum_fence: 1,
        }
    }

    #[test]
    fn control_signal_classes_and_audit_admission() {
        assert_eq!(control(1).class(), ControlClass::Control);
        assert_eq!(heartbeat(1).class(), ControlClass::Heartbeat);
        assert_eq!(fence(1, 1).class(), ControlClass::Fence);
        assert_eq!(audit_signal(valid_audit()).class(), ControlClass::Audit);

        let mut lane = ControlLane::with_config(config());
        assert_eq!(
            lane.enqueue(audit_signal(valid_audit())).unwrap(),
            EnqueueOutcome::Accepted
        );

        let mut invalid = valid_audit();
        invalid.schema_version = SchemaVersion::new(2, 0);
        assert_eq!(
            lane.enqueue(audit_signal(invalid)).unwrap_err(),
            ObservationError::InvalidRequest
        );
    }

    #[test]
    fn control_lanes_have_reserved_independent_capacity() {
        let mut lane = ControlLane::with_config(config());
        assert_eq!(lane.enqueue(control(1)).unwrap(), EnqueueOutcome::Accepted);
        assert_eq!(lane.enqueue(control(2)).unwrap(), EnqueueOutcome::Accepted);
        assert_eq!(lane.enqueue(control(3)).unwrap(), EnqueueOutcome::QueueFull);
        assert_eq!(lane.enqueue(fence(2, 3)).unwrap(), EnqueueOutcome::Accepted);
        assert_eq!(
            lane.enqueue(heartbeat(4)).unwrap(),
            EnqueueOutcome::Accepted
        );
        assert_eq!(
            lane.enqueue(audit_signal(valid_audit())).unwrap(),
            EnqueueOutcome::Accepted
        );

        let snapshot = lane.snapshot();
        assert_eq!(snapshot.queued_control, 2);
        assert_eq!(snapshot.rejected_control, 1);
        assert_eq!(snapshot.queued_fence, 1);
        assert_eq!(snapshot.queued_heartbeat, 1);
        assert_eq!(snapshot.queued_audit, 1);
        assert_eq!(snapshot.rejected_heartbeat, 0);
        assert_eq!(snapshot.rejected_audit, 0);
        assert_eq!(snapshot.rejected_fence, 0);
    }

    #[test]
    fn heartbeats_coalesce_to_the_latest_signal() {
        let mut lane = ControlLane::with_config(config());
        assert_eq!(
            lane.enqueue(heartbeat(1)).unwrap(),
            EnqueueOutcome::Accepted
        );
        assert_eq!(
            lane.enqueue(heartbeat(2)).unwrap(),
            EnqueueOutcome::Coalesced
        );

        let snapshot = lane.snapshot();
        assert_eq!(snapshot.queued_heartbeat, 1);
        assert_eq!(snapshot.coalesced_heartbeats, 1);
        assert_eq!(snapshot.rejected_heartbeat, 0);

        match lane.pop_next() {
            Some(ControlSignal::Heartbeat { at }) => assert_eq!(at, TimestampMs(2)),
            other => panic!("expected a coalesced heartbeat, got {other:?}"),
        }
        assert!(lane.pop_next().is_none());
    }

    #[test]
    fn pop_order_is_fence_then_control_then_heartbeat_then_audit() {
        let mut lane = ControlLane::default();
        assert_eq!(
            lane.enqueue(audit_signal(valid_audit())).unwrap(),
            EnqueueOutcome::Accepted
        );
        assert_eq!(
            lane.enqueue(heartbeat(1)).unwrap(),
            EnqueueOutcome::Accepted
        );
        assert_eq!(lane.enqueue(control(1)).unwrap(), EnqueueOutcome::Accepted);
        assert_eq!(lane.enqueue(fence(1, 1)).unwrap(), EnqueueOutcome::Accepted);

        let mut classes = Vec::new();
        while let Some(signal) = lane.pop_next() {
            classes.push(signal.class());
        }
        assert_eq!(
            classes,
            vec![
                ControlClass::Fence,
                ControlClass::Control,
                ControlClass::Heartbeat,
                ControlClass::Audit,
            ]
        );
    }

    #[test]
    fn control_lane_config_is_fail_closed() {
        ControlLaneConfig::default().validate().unwrap();
        let invalid_configs = [
            ControlLaneConfig {
                maximum_control: 0,
                ..ControlLaneConfig::default()
            },
            ControlLaneConfig {
                maximum_heartbeat: 0,
                ..ControlLaneConfig::default()
            },
            ControlLaneConfig {
                maximum_audit: 0,
                ..ControlLaneConfig::default()
            },
            ControlLaneConfig {
                maximum_fence: 0,
                ..ControlLaneConfig::default()
            },
        ];
        for invalid in invalid_configs {
            assert_eq!(
                invalid.validate().unwrap_err(),
                ObservationError::InvalidRequest
            );
        }

        let mut lane = ControlLane::with_config(ControlLaneConfig {
            maximum_control: 0,
            ..ControlLaneConfig::default()
        });
        assert_eq!(
            lane.enqueue(control(1)).unwrap_err(),
            ObservationError::InvalidRequest
        );
    }

    #[test]
    fn clear_drops_queued_signals_but_keeps_rejection_counters() {
        let mut lane = ControlLane::with_config(config());
        lane.enqueue(control(1)).unwrap();
        lane.enqueue(control(2)).unwrap();
        lane.enqueue(control(3)).unwrap();
        assert_eq!(lane.snapshot().rejected_control, 1);

        lane.clear();
        let snapshot = lane.snapshot();
        assert_eq!(snapshot.queued_control, 0);
        assert_eq!(snapshot.queued_heartbeat, 0);
        assert_eq!(snapshot.queued_audit, 0);
        assert_eq!(snapshot.queued_fence, 0);
        assert_eq!(snapshot.rejected_control, 1);
        assert!(lane.pop_next().is_none());
    }
}
