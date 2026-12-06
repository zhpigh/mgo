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
