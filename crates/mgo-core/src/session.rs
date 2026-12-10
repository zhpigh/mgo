use crate::domain::{ActionOutcome, ErrorCode, now_ms};
use crate::metrics::{SessionMetrics, SessionTelemetry};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, RwLock};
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

impl ControlOwner {
    pub fn kind_name(&self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Ai { .. } => "ai",
            Self::Human { .. } => "human",
        }
    }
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
enum OperationState {
    InFlight,
    Completed(ActionOutcome),
}

#[derive(Debug, Clone)]
pub struct DeviceSession {
    pub view: SessionView,
    ledger: HashMap<Uuid, OperationState>,
    telemetry: Arc<SessionTelemetry>,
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
/// device-wide 0ms human preemption across all sessions sharing a `device_id`,
/// and per-session in-flight + sealed `operation_id` idempotency ledger.
#[derive(Debug, Default)]
pub struct SessionManager {
    sessions: RwLock<HashMap<Uuid, DeviceSession>>,
}

impl SessionManager {
    pub fn new() -> Self {
        Self::default()
    }

    fn device_has_human(map: &HashMap<Uuid, DeviceSession>, device_id: &str) -> bool {
        map.values().any(|s| {
            s.view.device_id == device_id && matches!(s.view.owner, ControlOwner::Human { .. })
        })
    }

    pub fn open_session(&self, device_id: impl Into<String>, is_mock: bool) -> SessionView {
        let now = now_ms();
        let device_id = device_id.into();
        let mut map = self.sessions.write().expect("session lock");
        let owner = if Self::device_has_human(&map, &device_id) {
            ControlOwner::Human {
                since_ms: now,
                reason: "device_human_active".to_string(),
            }
        } else {
            ControlOwner::Idle
        };
        let view = SessionView {
            session_id: Uuid::new_v4(),
            device_id,
            is_mock,
            owner,
            fence_epoch: 1,
            created_at_ms: now,
            last_activity_ms: now,
        };
        map.insert(
            view.session_id,
            DeviceSession {
                view: view.clone(),
                ledger: HashMap::new(),
                telemetry: Arc::new(SessionTelemetry::new()),
            },
        );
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

    /// Retrieves a session view together with its lock-free per-session WS telemetry handle
    /// so the hot mirror loop never acquires `SessionManager`'s lock again.
    pub fn get_session_with_telemetry(
        &self,
        session_id: Uuid,
    ) -> Result<(SessionView, Arc<SessionTelemetry>), SessionError> {
        self.sessions
            .read()
            .expect("session lock")
            .get(&session_id)
            .map(|s| (s.view.clone(), Arc::clone(&s.telemetry)))
            .ok_or_else(|| SessionError::new(ErrorCode::NotFound, "session not found"))
    }

    /// Collects redacted real-time metrics for all active sessions sorted deterministically
    /// by `(device_id, session_id)`.
    pub fn list_session_metrics(&self) -> Vec<SessionMetrics> {
        let map = self.sessions.read().expect("session lock");
        let mut out: Vec<SessionMetrics> = map
            .values()
            .map(|s| {
                let snap = s.telemetry.snapshot();
                SessionMetrics {
                    session_id: s.view.session_id,
                    device_id: s.view.device_id.clone(),
                    owner_kind: s.view.owner.kind_name().to_string(),
                    fence_epoch: s.view.fence_epoch,
                    frames_sent: snap.frames_sent,
                    frames_dropped: snap.frames_dropped,
                    ws_latency_p50_ms: snap.ws_latency_p50_ms,
                    ws_latency_p95_ms: snap.ws_latency_p95_ms,
                    last_activity_ms: s.view.last_activity_ms.max(snap.last_frame_activity_ms),
                }
            })
            .collect();
        out.sort_by(|a, b| {
            a.device_id
                .cmp(&b.device_id)
                .then_with(|| a.session_id.cmp(&b.session_id))
        });
        out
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

    /// Atomically drains and closes all active sessions, returning their views.
    pub fn close_all_sessions(&self) -> Vec<SessionView> {
        let mut map = self.sessions.write().expect("session lock");
        map.drain().map(|(_, s)| s.view).collect()
    }

    /// 0ms immediate human takeover. Preempts EVERY session matching the same `device_id`,
    /// bumps `fence_epoch`, and invalidates all active AI leases on that device immediately
    /// without affecting sessions on other devices.
    pub fn human_takeover(
        &self,
        session_id: Uuid,
        reason: impl Into<String>,
    ) -> Result<SessionView, SessionError> {
        let mut map = self.sessions.write().expect("session lock");
        let device_id = map
            .get(&session_id)
            .ok_or_else(|| SessionError::new(ErrorCode::NotFound, "session not found"))?
            .view
            .device_id
            .clone();
        let now = now_ms();
        let reason = reason.into();
        for s in map.values_mut() {
            if s.view.device_id == device_id {
                s.view.owner = ControlOwner::Human {
                    since_ms: now,
                    reason: reason.clone(),
                };
                s.view.fence_epoch += 1;
                s.view.last_activity_ms = now;
            }
        }
        Ok(map.get(&session_id).expect("session present").view.clone())
    }

    /// 0ms preemption triggered by any human pointer/keyboard input event.
    /// Preempts EVERY session matching the same `device_id` and returns `(SessionView, preempted_any_ai)`.
    pub fn human_input_preempt(
        &self,
        session_id: Uuid,
        reason: impl Into<String>,
    ) -> Result<(SessionView, bool), SessionError> {
        let mut map = self.sessions.write().expect("session lock");
        let device_id = map
            .get(&session_id)
            .ok_or_else(|| SessionError::new(ErrorCode::NotFound, "session not found"))?
            .view
            .device_id
            .clone();
        let now = now_ms();
        let reason = reason.into();
        let mut was_ai = false;
        for s in map.values_mut() {
            if s.view.device_id == device_id {
                if matches!(s.view.owner, ControlOwner::Ai { .. }) {
                    was_ai = true;
                }
                if !matches!(s.view.owner, ControlOwner::Human { .. }) {
                    s.view.owner = ControlOwner::Human {
                        since_ms: now,
                        reason: reason.clone(),
                    };
                    s.view.fence_epoch += 1;
                }
                s.view.last_activity_ms = now;
            }
        }
        let view = map.get(&session_id).expect("session present").view.clone();
        Ok((view, was_ai))
    }

    /// Releases human control back to `Idle` across all sessions of that `device_id`,
    /// bumping `fence_epoch` on each transitioned session.
    pub fn human_release(&self, session_id: Uuid) -> Result<SessionView, SessionError> {
        let mut map = self.sessions.write().expect("session lock");
        let device_id = map
            .get(&session_id)
            .ok_or_else(|| SessionError::new(ErrorCode::NotFound, "session not found"))?
            .view
            .device_id
            .clone();
        let now = now_ms();
        for s in map.values_mut() {
            if s.view.device_id == device_id {
                if matches!(s.view.owner, ControlOwner::Human { .. }) {
                    s.view.owner = ControlOwner::Idle;
                    s.view.fence_epoch += 1;
                }
                s.view.last_activity_ms = now;
            }
        }
        Ok(map.get(&session_id).expect("session present").view.clone())
    }

    /// AI control acquisition. Fails closed with `HUMAN_CONTROL_ACTIVE` if ANY session
    /// on the same `device_id` is currently held by Human.
    pub fn ai_acquire(
        &self,
        session_id: Uuid,
        actor: impl Into<String>,
    ) -> Result<SessionView, SessionError> {
        let mut map = self.sessions.write().expect("session lock");
        let device_id = map
            .get(&session_id)
            .ok_or_else(|| SessionError::new(ErrorCode::NotFound, "session not found"))?
            .view
            .device_id
            .clone();
        if Self::device_has_human(&map, &device_id) {
            return Err(SessionError::new(
                ErrorCode::HumanControlActive,
                "human currently holds control on this device; AI cannot acquire lease",
            ));
        }
        let session = map.get_mut(&session_id).expect("session present");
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

    /// Validates that NO session on this `device_id` is Human-controlled, and that
    /// this session holds the active AI lease and matching monotonic fence epoch.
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
        if Self::device_has_human(&map, &session.view.device_id) {
            return Err(SessionError::new(
                ErrorCode::HumanControlActive,
                "human control is active on this device; AI action rejected",
            ));
        }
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

    /// Checks whether `operation_id` was already completed and sealed.
    pub fn lookup_operation(
        &self,
        session_id: Uuid,
        operation_id: Uuid,
    ) -> Result<Option<ActionOutcome>, SessionError> {
        let map = self.sessions.read().expect("session lock");
        let session = map
            .get(&session_id)
            .ok_or_else(|| SessionError::new(ErrorCode::NotFound, "session not found"))?;
        match session.ledger.get(&operation_id) {
            Some(OperationState::Completed(outcome)) => Ok(Some(outcome.clone())),
            Some(OperationState::InFlight) => Err(SessionError::new(
                ErrorCode::OperationInFlight,
                "operation_id is already in flight",
            )),
            None => Ok(None),
        }
    }

    /// Atomically reserves `operation_id` as `InFlight` before dispatch so concurrent
    /// duplicate requests cannot double-execute.
    /// Returns `Ok(Some(cached))` if already completed, `Ok(None)` if newly reserved,
    /// or `Err(OperationInFlight)` if another request with the same `operation_id` is running.
    pub fn reserve_operation(
        &self,
        session_id: Uuid,
        operation_id: Uuid,
    ) -> Result<Option<ActionOutcome>, SessionError> {
        let mut map = self.sessions.write().expect("session lock");
        let session = map
            .get_mut(&session_id)
            .ok_or_else(|| SessionError::new(ErrorCode::NotFound, "session not found"))?;
        match session.ledger.get(&operation_id) {
            Some(OperationState::Completed(outcome)) => Ok(Some(outcome.clone())),
            Some(OperationState::InFlight) => Err(SessionError::new(
                ErrorCode::OperationInFlight,
                "operation_id is already in flight; duplicate concurrent execution blocked",
            )),
            None => {
                session
                    .ledger
                    .insert(operation_id, OperationState::InFlight);
                Ok(None)
            }
        }
    }

    /// Releases an `InFlight` reservation when an action was NOT sent (e.g. rejected by
    /// high-risk approval gate or pre-action TOCTOU check). Never removes a completed entry.
    pub fn cancel_in_flight(&self, session_id: Uuid, operation_id: Uuid) {
        let mut map = self.sessions.write().expect("session lock");
        if let Some(session) = map.get_mut(&session_id)
            && matches!(
                session.ledger.get(&operation_id),
                Some(OperationState::InFlight)
            )
        {
            session.ledger.remove(&operation_id);
        }
    }

    /// Records the final outcome for `operation_id`. Once completed/sealed (especially
    /// `OutcomeUnknown`), an existing entry is never overwritten.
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
        if let Some(OperationState::Completed(existing)) = session.ledger.get(&operation_id) {
            return Ok(existing.clone());
        }
        session
            .ledger
            .insert(operation_id, OperationState::Completed(outcome.clone()));
        session.view.last_activity_ms = now_ms();
        Ok(outcome)
    }

    /// Ensures NO session on `device_id` is currently held by Human.
    pub fn assert_not_human_controlled(&self, device_id: &str) -> Result<(), SessionError> {
        let map = self.sessions.read().expect("session lock");
        if Self::device_has_human(&map, device_id) {
            return Err(SessionError::new(
                ErrorCode::HumanControlActive,
                "human holds control on target device; AI/remote control blocked",
            ));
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

        let stale = mgr.validate_ai_control(s.session_id, lease_id, 1);
        assert_eq!(stale.unwrap_err().code, ErrorCode::StaleFence);

        let (preempted, was_ai) = mgr
            .human_input_preempt(s.session_id, "ws_pointer_down")
            .unwrap();
        assert!(was_ai);
        assert_eq!(preempted.fence_epoch, 3);
        assert!(matches!(preempted.owner, ControlOwner::Human { .. }));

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

        let released = mgr.human_release(s.session_id).unwrap();
        assert_eq!(released.owner, ControlOwner::Idle);
        assert_eq!(released.fence_epoch, 4);
    }

    #[test]
    fn cross_session_human_input_preempts_same_device_only() {
        let mgr = SessionManager::new();
        // Mirror UI opens S1, AI opens S2 on the SAME phone; AI opens S3 on a DIFFERENT device.
        let s1_ui = mgr.open_session("mock-android-01", true);
        let s2_ai = mgr.open_session("mock-android-01", true);
        let s3_other = mgr.open_session("mock-desktop-01", true);

        let acq2 = mgr.ai_acquire(s2_ai.session_id, "ai-phone").unwrap();
        let lease2 = match acq2.owner {
            ControlOwner::Ai { lease_id, .. } => lease_id,
            _ => panic!("expected AI"),
        };
        let acq3 = mgr.ai_acquire(s3_other.session_id, "ai-desktop").unwrap();
        let lease3 = match acq3.owner {
            ControlOwner::Ai { lease_id, .. } => lease_id,
            _ => panic!("expected AI"),
        };

        // Human input on S1 immediately preempts S2 (same device_id), leaving S3 untouched!
        let (s1_after, was_ai) = mgr
            .human_input_preempt(s1_ui.session_id, "mirror_ui_click")
            .unwrap();
        assert!(was_ai);
        assert!(matches!(s1_after.owner, ControlOwner::Human { .. }));

        let s2_after = mgr.get_session(s2_ai.session_id).unwrap();
        assert!(matches!(s2_after.owner, ControlOwner::Human { .. }));
        assert!(s2_after.fence_epoch > acq2.fence_epoch);
        assert_eq!(
            mgr.validate_ai_control(s2_ai.session_id, lease2, acq2.fence_epoch)
                .unwrap_err()
                .code,
            ErrorCode::HumanControlActive
        );
        assert_eq!(
            mgr.ai_acquire(s2_ai.session_id, "ai-phone")
                .unwrap_err()
                .code,
            ErrorCode::HumanControlActive
        );

        // S3 on mock-desktop-01 MUST remain completely unaffected and AI-operable!
        assert!(
            mgr.validate_ai_control(s3_other.session_id, lease3, acq3.fence_epoch)
                .is_ok()
        );
    }

    #[test]
    fn outcome_unknown_is_permanently_sealed_and_in_flight_blocks_concurrent_dup() {
        let mgr = SessionManager::new();
        let s = mgr.open_session("mock-android-01", true);
        let op = Uuid::new_v4();

        assert_eq!(mgr.reserve_operation(s.session_id, op).unwrap(), None);
        assert_eq!(
            mgr.reserve_operation(s.session_id, op).unwrap_err().code,
            ErrorCode::OperationInFlight
        );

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
            mgr.reserve_operation(s.session_id, op).unwrap(),
            Some(unknown.clone())
        );
        assert_eq!(
            mgr.lookup_operation(s.session_id, op).unwrap(),
            Some(unknown)
        );
    }
}
