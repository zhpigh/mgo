use crate::domain::{ActionOutcome, ErrorCode, now_ms};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::RwLock;
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ControlOwner {
    Idle,
    Ai {
        lease_id: Uuid,
        actor: String,
        acquired_at_ms: u64,
    },
    Human {
        since_ms: u64,
        reason: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionView {
    pub session_id: Uuid,
    pub device_id: String,
    pub is_mock: bool,
    pub owner: ControlOwner,
    pub fence_epoch: u64,
    pub created_at_ms: u64,
    pub last_activity_ms: u64,
}

#[derive(Debug, Clone)]
pub struct DeviceSession {
    pub view: SessionView,
    ledger: HashMap<Uuid, ActionOutcome>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionError {
    pub code: ErrorCode,
    pub message: String,
}

impl SessionError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

/// Unified preemptive session state machine with monotonic `fence_epoch`,
/// 0ms human preemption, and per-session `operation_id` idempotency ledger.
#[derive(Debug, Default)]
pub struct SessionManager {
    sessions: RwLock<HashMap<Uuid, DeviceSession>>,
}

impl SessionManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn open_session(&self, device_id: impl Into<String>, is_mock: bool) -> SessionView {
        let now = now_ms();
        let view = SessionView {
            session_id: Uuid::new_v4(),
            device_id: device_id.into(),
            is_mock,
            owner: ControlOwner::Idle,
            fence_epoch: 1,
            created_at_ms: now,
            last_activity_ms: now,
        };
        let session = DeviceSession {
            view: view.clone(),
            ledger: HashMap::new(),
        };
        self.sessions
            .write()
            .expect("session lock")
            .insert(view.session_id, session);
        view
    }

    pub fn get_session(&self, session_id: Uuid) -> Result<SessionView, SessionError> {
        self.sessions
            .read()
            .expect("session lock")
            .get(&session_id)
            .map(|s| s.view.clone())
            .ok_or_else(|| SessionError::new(ErrorCode::NotFound, "session not found"))
    }

    pub fn find_by_device(&self, device_id: &str) -> Option<SessionView> {
        self.sessions
            .read()
            .expect("session lock")
            .values()
            .find(|s| s.view.device_id == device_id)
            .map(|s| s.view.clone())
    }

    pub fn list_sessions(&self) -> Vec<SessionView> {
        self.sessions
            .read()
            .expect("session lock")
            .values()
            .map(|s| s.view.clone())
            .collect()
    }

    pub fn close_session(&self, session_id: Uuid) -> Result<SessionView, SessionError> {
        self.sessions
            .write()
            .expect("session lock")
            .remove(&session_id)
            .map(|s| s.view)
            .ok_or_else(|| SessionError::new(ErrorCode::NotFound, "session not found"))
    }

    /// 0ms immediate human takeover. Always wins over AI or Idle, bumps `fence_epoch`,
    /// and invalidates any active AI lease immediately.
    pub fn human_takeover(
        &self,
        session_id: Uuid,
        reason: impl Into<String>,
    ) -> Result<SessionView, SessionError> {
        let mut map = self.sessions.write().expect("session lock");
        let session = map
            .get_mut(&session_id)
            .ok_or_else(|| SessionError::new(ErrorCode::NotFound, "session not found"))?;
        let now = now_ms();
        session.view.owner = ControlOwner::Human {
            since_ms: now,
            reason: reason.into(),
        };
        session.view.fence_epoch += 1;
        session.view.last_activity_ms = now;
        Ok(session.view.clone())
    }

    /// 0ms preemption triggered by any human pointer/keyboard input event.
    /// Returns `(SessionView, preempted_ai)` so callers can audit transitions.
    pub fn human_input_preempt(
        &self,
        session_id: Uuid,
        reason: impl Into<String>,
    ) -> Result<(SessionView, bool), SessionError> {
        let mut map = self.sessions.write().expect("session lock");
        let session = map
            .get_mut(&session_id)
            .ok_or_else(|| SessionError::new(ErrorCode::NotFound, "session not found"))?;
        let now = now_ms();
        let was_ai = matches!(session.view.owner, ControlOwner::Ai { .. });
        if !matches!(session.view.owner, ControlOwner::Human { .. }) {
            session.view.owner = ControlOwner::Human {
                since_ms: now,
                reason: reason.into(),
            };
            session.view.fence_epoch += 1;
        }
        session.view.last_activity_ms = now;
        Ok((session.view.clone(), was_ai))
    }

    /// Releases human control back to `Idle` and bumps `fence_epoch`.
    pub fn human_release(&self, session_id: Uuid) -> Result<SessionView, SessionError> {
        let mut map = self.sessions.write().expect("session lock");
        let session = map
            .get_mut(&session_id)
            .ok_or_else(|| SessionError::new(ErrorCode::NotFound, "session not found"))?;
        let now = now_ms();
        if matches!(session.view.owner, ControlOwner::Human { .. }) {
            session.view.owner = ControlOwner::Idle;
            session.view.fence_epoch += 1;
        }
        session.view.last_activity_ms = now;
        Ok(session.view.clone())
    }

    /// AI control acquisition. Fails closed with `HUMAN_CONTROL_ACTIVE` while Human owns control.
    pub fn ai_acquire(
        &self,
        session_id: Uuid,
        actor: impl Into<String>,
    ) -> Result<SessionView, SessionError> {
        let mut map = self.sessions.write().expect("session lock");
        let session = map
            .get_mut(&session_id)
            .ok_or_else(|| SessionError::new(ErrorCode::NotFound, "session not found"))?;
        if matches!(session.view.owner, ControlOwner::Human { .. }) {
            return Err(SessionError::new(
                ErrorCode::HumanControlActive,
                "human currently holds control; AI cannot acquire lease",
            ));
        }
        let now = now_ms();
        session.view.owner = ControlOwner::Ai {
            lease_id: Uuid::new_v4(),
            actor: actor.into(),
            acquired_at_ms: now,
        };
        session.view.fence_epoch += 1;
        session.view.last_activity_ms = now;
        Ok(session.view.clone())
    }

    /// Validates that AI currently holds the active lease and matching monotonic fence epoch.
    pub fn validate_ai_control(
        &self,
        session_id: Uuid,
        lease_id: Uuid,
        expected_fence_epoch: u64,
    ) -> Result<SessionView, SessionError> {
        let map = self.sessions.read().expect("session lock");
        let session = map
            .get(&session_id)
            .ok_or_else(|| SessionError::new(ErrorCode::NotFound, "session not found"))?;
        match &session.view.owner {
            ControlOwner::Human { .. } => Err(SessionError::new(
                ErrorCode::HumanControlActive,
                "human control is active; AI action rejected",
            )),
            ControlOwner::Idle => Err(SessionError::new(
                ErrorCode::LeaseRequired,
                "no active AI lease; call ai/acquire first",
            )),
            ControlOwner::Ai {
                lease_id: active_lease,
                ..
            } => {
                if *active_lease != lease_id {
                    return Err(SessionError::new(
                        ErrorCode::LeaseRequired,
                        "lease_id does not match active AI lease",
                    ));
                }
                if session.view.fence_epoch != expected_fence_epoch {
                    return Err(SessionError::new(
                        ErrorCode::StaleFence,
                        format!(
                            "expected fence_epoch {}, current is {}",
                            expected_fence_epoch, session.view.fence_epoch
                        ),
                    ));
                }
                Ok(session.view.clone())
            }
        }
    }

    /// Checks whether `operation_id` was already executed or sealed.
    pub fn lookup_operation(
        &self,
        session_id: Uuid,
        operation_id: Uuid,
    ) -> Result<Option<ActionOutcome>, SessionError> {
        let map = self.sessions.read().expect("session lock");
        let session = map
            .get(&session_id)
            .ok_or_else(|| SessionError::new(ErrorCode::NotFound, "session not found"))?;
        Ok(session.ledger.get(&operation_id).cloned())
    }

    /// Records the final outcome for `operation_id`. Once sealed (especially `OutcomeUnknown`),
    /// an existing entry is never overwritten.
    pub fn record_operation(
        &self,
        session_id: Uuid,
        operation_id: Uuid,
        outcome: ActionOutcome,
    ) -> Result<ActionOutcome, SessionError> {
        let mut map = self.sessions.write().expect("session lock");
        let session = map
            .get_mut(&session_id)
            .ok_or_else(|| SessionError::new(ErrorCode::NotFound, "session not found"))?;
        if let Some(existing) = session.ledger.get(&operation_id) {
            return Ok(existing.clone());
        }
        session.ledger.insert(operation_id, outcome.clone());
        session.view.last_activity_ms = now_ms();
        Ok(outcome)
    }

    /// Ensures any active session on `device_id` is NOT currently held by Human.
    /// Used by remote peer control paths so local human preemption ALWAYS blocks remote AI too.
    pub fn assert_not_human_controlled(&self, device_id: &str) -> Result<(), SessionError> {
        let map = self.sessions.read().expect("session lock");
        for s in map.values() {
            if s.view.device_id == device_id && matches!(s.view.owner, ControlOwner::Human { .. }) {
                return Err(SessionError::new(
                    ErrorCode::HumanControlActive,
                    "human holds local control on target device; remote control blocked",
                ));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_ms_human_preemption_blocks_ai_and_bumps_fence() {
        let mgr = SessionManager::new();
        let s = mgr.open_session("mock-android-01", true);
        assert_eq!(s.fence_epoch, 1);

        let acquired = mgr.ai_acquire(s.session_id, "agent-1").unwrap();
        let lease_id = match acquired.owner {
            ControlOwner::Ai { lease_id, .. } => lease_id,
            _ => panic!("expected AI owner"),
        };
        assert_eq!(acquired.fence_epoch, 2);

        // Stale fence fails closed
        let stale = mgr.validate_ai_control(s.session_id, lease_id, 1);
        assert_eq!(stale.unwrap_err().code, ErrorCode::StaleFence);

        // Human input preempts in 0ms
        let (preempted, was_ai) = mgr
            .human_input_preempt(s.session_id, "ws_pointer_down")
            .unwrap();
        assert!(was_ai);
        assert_eq!(preempted.fence_epoch, 3);
        assert!(matches!(preempted.owner, ControlOwner::Human { .. }));

        // AI action & acquire both fail with HUMAN_CONTROL_ACTIVE
        assert_eq!(
            mgr.validate_ai_control(s.session_id, lease_id, 3)
                .unwrap_err()
                .code,
            ErrorCode::HumanControlActive
        );
        assert_eq!(
            mgr.ai_acquire(s.session_id, "agent-1").unwrap_err().code,
            ErrorCode::HumanControlActive
        );

        // Human release restores Idle and bumps fence
        let released = mgr.human_release(s.session_id).unwrap();
        assert_eq!(released.owner, ControlOwner::Idle);
        assert_eq!(released.fence_epoch, 4);
    }

    #[test]
    fn outcome_unknown_is_permanently_sealed() {
        let mgr = SessionManager::new();
        let s = mgr.open_session("mock-android-01", true);
        let op = Uuid::new_v4();
        let unknown = ActionOutcome::OutcomeUnknown {
            reason: "transport dropped after send".into(),
        };
        mgr.record_operation(s.session_id, op, unknown.clone())
            .unwrap();

        let overwrite_attempt = ActionOutcome::NotSent {
            code: ErrorCode::Internal,
            reason: "should not overwrite".into(),
        };
        let returned = mgr
            .record_operation(s.session_id, op, overwrite_attempt)
            .unwrap();
        assert_eq!(returned, unknown);
        assert_eq!(
            mgr.lookup_operation(s.session_id, op).unwrap(),
            Some(unknown)
        );
    }
}
