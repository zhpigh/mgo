use crate::domain::{ActionOutcome, ErrorCode, now_ms};
use crate::metrics::{SessionMetrics, SessionTelemetry};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use uuid::Uuid;

/// Control owner reason assigned by transient mirror WebSocket human input events.
/// Only sessions whose device-wide human ownership has this exact reason are eligible
/// for automatic idle release back to [`ControlOwner::Idle`].
pub const WS_HUMAN_INPUT_REASON: &str = "ws_human_input";

/// Default AI control lease TTL (30 seconds) so crashed or abandoned AI agents
/// never lock a device indefinitely. Active AI actions refresh this TTL on every
/// valid `validate_ai_control` check.
pub const DEFAULT_AI_LEASE_TTL_MS: u64 = 30_000;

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
    ai_lease_expires_at_ms: Option<u64>,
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
/// device-wide single-AI mutual exclusion with bounded lease TTL auto-expiration,
/// and per-session in-flight + sealed `operation_id` idempotency ledger.
#[derive(Debug)]
pub struct SessionManager {
    sessions: RwLock<HashMap<Uuid, DeviceSession>>,
    ai_lease_ttl_ms: u64,
}

impl Default for SessionManager {
    fn default() -> Self {
        Self {
            sessions: RwLock::new(HashMap::new()),
            ai_lease_ttl_ms: DEFAULT_AI_LEASE_TTL_MS,
        }
    }
}

impl SessionManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a `SessionManager` with an explicit AI lease TTL in milliseconds
    /// (clamped to at least 1ms so leases always have a positive validity window).
    pub fn with_ai_lease_ttl_ms(ttl_ms: u64) -> Self {
        Self {
            sessions: RwLock::new(HashMap::new()),
            ai_lease_ttl_ms: ttl_ms.max(1),
        }
    }

    /// Configured AI lease TTL in milliseconds.
    pub fn ai_lease_ttl_ms(&self) -> u64 {
        self.ai_lease_ttl_ms
    }

    fn has_stale_ai_lease(map: &HashMap<Uuid, DeviceSession>, now: u64) -> bool {
        map.values().any(|s| {
            matches!(s.view.owner, ControlOwner::Ai { .. })
                && s.ai_lease_expires_at_ms.is_some_and(|exp| now >= exp)
        })
    }

    /// Lazily transitions every expired `ControlOwner::Ai` lease back to `ControlOwner::Idle`
    /// and bumps its monotonic `fence_epoch`.
    fn expire_stale_ai_leases_in_map(map: &mut HashMap<Uuid, DeviceSession>, now: u64) -> usize {
        let mut expired = 0usize;
        for s in map.values_mut() {
            if matches!(s.view.owner, ControlOwner::Ai { .. })
                && s.ai_lease_expires_at_ms.is_some_and(|exp| now >= exp)
            {
                s.view.owner = ControlOwner::Idle;
                s.view.fence_epoch += 1;
                s.view.last_activity_ms = now;
                s.ai_lease_expires_at_ms = None;
                expired += 1;
            }
        }
        expired
    }

    fn expire_stale_ai_leases_if_needed(&self, now: u64) {
        let needs_expire = {
            let map = self.sessions.read().expect("session lock");
            Self::has_stale_ai_lease(&map, now)
        };
        if needs_expire {
            let mut map = self.sessions.write().expect("session lock");
            Self::expire_stale_ai_leases_in_map(&mut map, now);
        }
    }

    fn device_has_human(map: &HashMap<Uuid, DeviceSession>, device_id: &str) -> bool {
        map.values().any(|s| {
            s.view.device_id == device_id && matches!(s.view.owner, ControlOwner::Human { .. })
        })
    }

    /// Determines the inherited human owner reason + latest activity timestamp when opening
    /// a new session on `device_id` while human control is active.
    ///
    /// - Returns `None` if no session on `device_id` is Human-owned.
    /// - Returns `Some(("device_human_active", None))` if ANY session on `device_id` has an
    ///   explicit human takeover (`reason != WS_HUMAN_INPUT_REASON`), preserving latched behavior.
    /// - Returns `Some((WS_HUMAN_INPUT_REASON, Some(latest_activity_ms)))` if ALL Human sessions
    ///   on `device_id` are transient WS human input, so opening a sibling session still blocks
    ///   AI with `HUMAN_CONTROL_ACTIVE` without poisoning or resetting idle auto-release.
    fn device_inherited_human(
        map: &HashMap<Uuid, DeviceSession>,
        device_id: &str,
    ) -> Option<(&'static str, Option<u64>)> {
        let mut saw_ws_human = false;
        let mut latest_activity_ms = 0u64;
        for s in map.values() {
            if s.view.device_id == device_id {
                latest_activity_ms = latest_activity_ms.max(s.view.last_activity_ms);
                if let ControlOwner::Human { reason, .. } = &s.view.owner {
                    if reason != WS_HUMAN_INPUT_REASON {
                        return Some(("device_human_active", None));
                    }
                    saw_ws_human = true;
                }
            }
        }
        if saw_ws_human {
            Some((
                WS_HUMAN_INPUT_REASON,
                (latest_activity_ms > 0).then_some(latest_activity_ms),
            ))
        } else {
            None
        }
    }

    pub fn open_session(&self, device_id: impl Into<String>, is_mock: bool) -> SessionView {
        let now = now_ms();
        let device_id = device_id.into();
        let mut map = self.sessions.write().expect("session lock");
        Self::expire_stale_ai_leases_in_map(&mut map, now);
        let (owner, last_activity_ms) = match Self::device_inherited_human(&map, &device_id) {
            Some((reason, inherited_activity)) => (
                ControlOwner::Human {
                    since_ms: now,
                    reason: reason.to_string(),
                },
                inherited_activity.unwrap_or(now),
            ),
            None => (ControlOwner::Idle, now),
        };
        let view = SessionView {
            session_id: Uuid::new_v4(),
            device_id,
            is_mock,
            owner,
            fence_epoch: 1,
            created_at_ms: now,
            last_activity_ms,
        };
        map.insert(
            view.session_id,
            DeviceSession {
                view: view.clone(),
                ledger: HashMap::new(),
                telemetry: Arc::new(SessionTelemetry::new()),
                ai_lease_expires_at_ms: None,
            },
        );
        view
    }

    pub fn get_session(&self, session_id: Uuid) -> Result<SessionView, SessionError> {
        self.get_session_at(session_id, now_ms())
    }

    /// Deterministic-clock variant of [`Self::get_session`] that lazily expires stale AI leases.
    pub fn get_session_at(&self, session_id: Uuid, now: u64) -> Result<SessionView, SessionError> {
        self.expire_stale_ai_leases_if_needed(now);
        self.sessions
            .read()
            .expect("session lock")
            .get(&session_id)
            .map(|s| s.view.clone())
            .ok_or_else(|| SessionError::new(ErrorCode::NotFound, "session not found"))
    }

    /// Returns the active AI lease expiration timestamp (epoch ms) for `session_id`,
    /// or `Ok(None)` when the session does not currently hold a non-expired AI lease.
    pub fn ai_lease_expires_at_ms(&self, session_id: Uuid) -> Result<Option<u64>, SessionError> {
        self.ai_lease_expires_at_ms_at(session_id, now_ms())
    }

    /// Deterministic-clock variant of [`Self::ai_lease_expires_at_ms`].
    pub fn ai_lease_expires_at_ms_at(
        &self,
        session_id: Uuid,
        now: u64,
    ) -> Result<Option<u64>, SessionError> {
        self.expire_stale_ai_leases_if_needed(now);
        self.sessions
            .read()
            .expect("session lock")
            .get(&session_id)
            .map(|s| s.ai_lease_expires_at_ms)
            .ok_or_else(|| SessionError::new(ErrorCode::NotFound, "session not found"))
    }

    /// Retrieves a session view together with its lock-free per-session WS telemetry handle
    /// so the hot mirror loop never acquires `SessionManager`'s lock again.
    pub fn get_session_with_telemetry(
        &self,
        session_id: Uuid,
    ) -> Result<(SessionView, Arc<SessionTelemetry>), SessionError> {
        self.expire_stale_ai_leases_if_needed(now_ms());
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
        self.expire_stale_ai_leases_if_needed(now_ms());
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
        self.expire_stale_ai_leases_if_needed(now_ms());
        self.sessions
            .read()
            .expect("session lock")
            .values()
            .find(|s| s.view.device_id == device_id)
            .map(|s| s.view.clone())
    }

    pub fn list_sessions(&self) -> Vec<SessionView> {
        self.expire_stale_ai_leases_if_needed(now_ms());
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
                s.ai_lease_expires_at_ms = None;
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
        let now = now_ms();
        Self::expire_stale_ai_leases_in_map(&mut map, now);
        let device_id = map
            .get(&session_id)
            .ok_or_else(|| SessionError::new(ErrorCode::NotFound, "session not found"))?
            .view
            .device_id
            .clone();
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
                s.ai_lease_expires_at_ms = None;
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

    fn release_device_ws_human_in_map(
        map: &mut HashMap<Uuid, DeviceSession>,
        device_id: &str,
        idle_ms: u64,
        now: u64,
    ) -> bool {
        let mut has_ws_human = false;
        let mut latest_activity_ms = 0u64;
        for s in map.values() {
            if s.view.device_id == device_id {
                latest_activity_ms = latest_activity_ms.max(s.view.last_activity_ms);
                if let ControlOwner::Human { reason, .. } = &s.view.owner {
                    if reason != WS_HUMAN_INPUT_REASON {
                        return false;
                    }
                    has_ws_human = true;
                }
            }
        }
        if !has_ws_human || now.saturating_sub(latest_activity_ms) < idle_ms {
            return false;
        }
        for s in map.values_mut() {
            if s.view.device_id == device_id
                && matches!(
                    &s.view.owner,
                    ControlOwner::Human { reason, .. } if reason == WS_HUMAN_INPUT_REASON
                )
            {
                s.view.owner = ControlOwner::Idle;
                s.view.fence_epoch += 1;
                s.view.last_activity_ms = now;
            }
        }
        true
    }

    /// Auto-releases transient WebSocket human input ownership (`reason == "ws_human_input"`)
    /// back to [`ControlOwner::Idle`] across all sessions sharing `session_id`'s `device_id`
    /// once the device has been idle for at least `idle_ms`.
    ///
    /// Security invariant (fail-closed):
    /// - Returns `Ok(None)` without modifying state if ANY session on that `device_id` holds
    ///   an explicit human takeover (`reason != "ws_human_input"`).
    /// - Returns `Ok(None)` if no session on that `device_id` holds `"ws_human_input"`.
    /// - Returns `Ok(None)` if the latest `last_activity_ms` across all sessions on that
    ///   `device_id` is newer than `idle_ms`.
    pub fn release_ws_human_if_idle(
        &self,
        session_id: Uuid,
        idle_ms: u64,
    ) -> Result<Option<SessionView>, SessionError> {
        self.release_ws_human_if_idle_at(session_id, idle_ms, now_ms())
    }

    /// Deterministic-clock variant of [`Self::release_ws_human_if_idle`].
    pub fn release_ws_human_if_idle_at(
        &self,
        session_id: Uuid,
        idle_ms: u64,
        now: u64,
    ) -> Result<Option<SessionView>, SessionError> {
        let mut map = self.sessions.write().expect("session lock");
        let device_id = map
            .get(&session_id)
            .ok_or_else(|| SessionError::new(ErrorCode::NotFound, "session not found"))?
            .view
            .device_id
            .clone();
        if !Self::release_device_ws_human_in_map(&mut map, &device_id, idle_ms, now) {
            return Ok(None);
        }
        Ok(Some(
            map.get(&session_id).expect("session present").view.clone(),
        ))
    }

    /// Releases transient `"ws_human_input"` ownership across all remaining sessions on `device_id`
    /// once idle for at least `idle_ms`, even if the originating mirror session was already closed.
    /// Never releases if any session on `device_id` holds an explicit takeover (`reason != "ws_human_input"`).
    pub fn release_device_ws_human_if_idle(
        &self,
        device_id: &str,
        idle_ms: u64,
    ) -> Option<SessionView> {
        let mut map = self.sessions.write().expect("session lock");
        let now = now_ms();
        if !Self::release_device_ws_human_in_map(&mut map, device_id, idle_ms, now) {
            return None;
        }
        map.values()
            .find(|s| s.view.device_id == device_id)
            .map(|s| s.view.clone())
    }

    /// Returns remaining milliseconds until `session_id`'s device becomes eligible for transient
    /// `"ws_human_input"` idle release, or `Ok(None)` if the device is not purely owned by
    /// `"ws_human_input"` (e.g. Idle, AI, or explicit human takeover).
    pub fn ws_human_idle_remaining_ms(
        &self,
        session_id: Uuid,
        idle_ms: u64,
    ) -> Result<Option<u64>, SessionError> {
        let map = self.sessions.read().expect("session lock");
        let device_id = &map
            .get(&session_id)
            .ok_or_else(|| SessionError::new(ErrorCode::NotFound, "session not found"))?
            .view
            .device_id;
        let mut has_ws_human = false;
        let mut latest_activity_ms = 0u64;
        for s in map.values() {
            if s.view.device_id == *device_id {
                latest_activity_ms = latest_activity_ms.max(s.view.last_activity_ms);
                if let ControlOwner::Human { reason, .. } = &s.view.owner {
                    if reason != WS_HUMAN_INPUT_REASON {
                        return Ok(None);
                    }
                    has_ws_human = true;
                }
            }
        }
        if !has_ws_human {
            return Ok(None);
        }
        let elapsed = now_ms().saturating_sub(latest_activity_ms);
        Ok(Some(idle_ms.saturating_sub(elapsed)))
    }

    /// AI control acquisition.
    ///
    /// - Lazily expires any stale AI leases before evaluating ownership.
    /// - Fails closed with `HUMAN_CONTROL_ACTIVE` if ANY session on the same `device_id`
    ///   is currently held by Human.
    /// - Enforces device-wide single-AI mutual exclusion: fails closed with `LEASE_REQUIRED`
    ///   if ANOTHER session on the same `device_id` currently holds a non-expired AI lease.
    /// - Same-session re-acquire refreshes the lease TTL cleanly.
    pub fn ai_acquire(
        &self,
        session_id: Uuid,
        actor: impl Into<String>,
    ) -> Result<SessionView, SessionError> {
        self.ai_acquire_at(session_id, actor, now_ms())
    }

    /// Deterministic-clock variant of [`Self::ai_acquire`].
    pub fn ai_acquire_at(
        &self,
        session_id: Uuid,
        actor: impl Into<String>,
        now: u64,
    ) -> Result<SessionView, SessionError> {
        let mut map = self.sessions.write().expect("session lock");
        Self::expire_stale_ai_leases_in_map(&mut map, now);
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
        if let Some((holder_sid, holder_actor)) = map.iter().find_map(|(&sid, s)| {
            if sid != session_id
                && s.view.device_id == device_id
                && let ControlOwner::Ai { actor, .. } = &s.view.owner
            {
                Some((sid, actor.clone()))
            } else {
                None
            }
        }) {
            return Err(SessionError::new(
                ErrorCode::LeaseRequired,
                format!(
                    "another AI session ({holder_sid}, actor={holder_actor}) already holds an active lease on this device"
                ),
            ));
        }
        let session = map.get_mut(&session_id).expect("session present");
        session.view.owner = ControlOwner::Ai {
            lease_id: Uuid::new_v4(),
            actor: actor.into(),
            acquired_at_ms: now,
        };
        session.view.fence_epoch += 1;
        session.view.last_activity_ms = now;
        session.ai_lease_expires_at_ms = Some(now.saturating_add(self.ai_lease_ttl_ms));
        Ok(session.view.clone())
    }

    /// Explicitly releases an active AI lease on `session_id` back to `ControlOwner::Idle`,
    /// bumping `fence_epoch`. Fails closed with `HUMAN_CONTROL_ACTIVE` if human control is active
    /// (AI can never release human ownership). Calling on an already-`Idle` session is idempotent.
    pub fn ai_release(&self, session_id: Uuid) -> Result<SessionView, SessionError> {
        self.ai_release_at(session_id, now_ms())
    }

    /// Deterministic-clock variant of [`Self::ai_release`].
    pub fn ai_release_at(&self, session_id: Uuid, now: u64) -> Result<SessionView, SessionError> {
        let mut map = self.sessions.write().expect("session lock");
        Self::expire_stale_ai_leases_in_map(&mut map, now);
        let session = map
            .get_mut(&session_id)
            .ok_or_else(|| SessionError::new(ErrorCode::NotFound, "session not found"))?;
        match &session.view.owner {
            ControlOwner::Human { .. } => Err(SessionError::new(
                ErrorCode::HumanControlActive,
                "cannot release AI lease while human control is active",
            )),
            ControlOwner::Idle => {
                session.ai_lease_expires_at_ms = None;
                Ok(session.view.clone())
            }
            ControlOwner::Ai { .. } => {
                session.view.owner = ControlOwner::Idle;
                session.view.fence_epoch += 1;
                session.view.last_activity_ms = now;
                session.ai_lease_expires_at_ms = None;
                Ok(session.view.clone())
            }
        }
    }

    /// Validates that NO session on this `device_id` is Human-controlled, and that
    /// this session holds the active non-expired AI lease and matching monotonic fence epoch.
    /// On success, refreshes the AI lease TTL so active multi-step AI tasks never expire mid-flight.
    pub fn validate_ai_control(
        &self,
        session_id: Uuid,
        lease_id: Uuid,
        expected_fence_epoch: u64,
    ) -> Result<SessionView, SessionError> {
        self.validate_ai_control_at(session_id, lease_id, expected_fence_epoch, now_ms())
    }

    /// Deterministic-clock variant of [`Self::validate_ai_control`].
    pub fn validate_ai_control_at(
        &self,
        session_id: Uuid,
        lease_id: Uuid,
        expected_fence_epoch: u64,
        now: u64,
    ) -> Result<SessionView, SessionError> {
        let mut map = self.sessions.write().expect("session lock");
        Self::expire_stale_ai_leases_in_map(&mut map, now);
        let device_id = map
            .get(&session_id)
            .ok_or_else(|| SessionError::new(ErrorCode::NotFound, "session not found"))?
            .view
            .device_id
            .clone();
        if Self::device_has_human(&map, &device_id) {
            return Err(SessionError::new(
                ErrorCode::HumanControlActive,
                "human control is active on this device; AI action rejected",
            ));
        }
        let session = map.get_mut(&session_id).expect("session present");
        match &session.view.owner {
            ControlOwner::Human { .. } => Err(SessionError::new(
                ErrorCode::HumanControlActive,
                "human control is active; AI action rejected",
            )),
            ControlOwner::Idle => Err(SessionError::new(
                ErrorCode::LeaseRequired,
                "no active AI lease (missing or expired); call ai/acquire first",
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
                session.ai_lease_expires_at_ms = Some(now.saturating_add(self.ai_lease_ttl_ms));
                session.view.last_activity_ms = now;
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

    #[test]
    fn ws_human_input_auto_releases_after_idle_and_bumps_fence() {
        let mgr = SessionManager::new();
        let s1 = mgr.open_session("mock-android-01", true);
        let s2 = mgr.open_session("mock-android-01", true);

        let (preempted, was_ai) = mgr
            .human_input_preempt(s1.session_id, WS_HUMAN_INPUT_REASON)
            .unwrap();
        assert!(!was_ai);
        assert_eq!(preempted.fence_epoch, 2);
        assert!(matches!(
            preempted.owner,
            ControlOwner::Human { ref reason, .. } if reason == WS_HUMAN_INPUT_REASON
        ));

        // Before idle_ms elapses -> does NOT release.
        let before = preempted.last_activity_ms + 4_999;
        assert_eq!(
            mgr.release_ws_human_if_idle_at(s1.session_id, 5_000, before)
                .unwrap(),
            None
        );
        assert_eq!(
            mgr.ai_acquire(s2.session_id, "ai-1").unwrap_err().code,
            ErrorCode::HumanControlActive
        );

        // At idle_ms -> transitions all ws_human_input sessions on device to Idle & bumps fence.
        let after = preempted.last_activity_ms + 5_000;
        let released = mgr
            .release_ws_human_if_idle_at(s1.session_id, 5_000, after)
            .unwrap()
            .expect("should release after idle_ms");
        assert_eq!(released.owner, ControlOwner::Idle);
        assert_eq!(released.fence_epoch, 3);
        assert_eq!(released.last_activity_ms, after);

        let s2_after = mgr.get_session(s2.session_id).unwrap();
        assert_eq!(s2_after.owner, ControlOwner::Idle);
        assert_eq!(s2_after.fence_epoch, 3);

        // AI can acquire lease again cleanly without 409.
        let acquired = mgr.ai_acquire(s2.session_id, "ai-1").unwrap();
        assert!(matches!(acquired.owner, ControlOwner::Ai { .. }));
    }

    #[test]
    fn explicit_human_takeover_never_auto_releases() {
        let mgr = SessionManager::new();
        let s1 = mgr.open_session("mock-android-01", true);
        let s2 = mgr.open_session("mock-android-01", true);

        for explicit_reason in ["manual", "user_button", "desktop_shortcut_takeover"] {
            let taken = mgr.human_takeover(s1.session_id, explicit_reason).unwrap();
            assert!(matches!(
                taken.owner,
                ControlOwner::Human { ref reason, .. } if reason == explicit_reason
            ));

            // Subsequent WS input MUST NOT overwrite explicit takeover reason or unlock auto-release.
            let (after_ws, _) = mgr
                .human_input_preempt(s1.session_id, WS_HUMAN_INPUT_REASON)
                .unwrap();
            assert!(matches!(
                after_ws.owner,
                ControlOwner::Human { ref reason, .. } if reason == explicit_reason
            ));

            let far_future = after_ws.last_activity_ms + 3_600_000;
            assert_eq!(
                mgr.release_ws_human_if_idle_at(s1.session_id, 5_000, far_future)
                    .unwrap(),
                None
            );
            assert_eq!(
                mgr.release_device_ws_human_if_idle("mock-android-01", 0),
                None
            );
            assert_eq!(
                mgr.ws_human_idle_remaining_ms(s1.session_id, 5_000)
                    .unwrap(),
                None
            );
            assert_eq!(
                mgr.ai_acquire(s2.session_id, "ai-1").unwrap_err().code,
                ErrorCode::HumanControlActive
            );

            // Explicit human_release still works cleanly.
            let released = mgr.human_release(s1.session_id).unwrap();
            assert_eq!(released.owner, ControlOwner::Idle);
        }
    }

    #[test]
    fn recent_input_updates_last_activity_and_prevents_premature_release() {
        let mgr = SessionManager::new();
        let s1 = mgr.open_session("mock-android-01", true);
        let s2 = mgr.open_session("mock-android-01", true);

        let (first, _) = mgr
            .human_input_preempt(s1.session_id, WS_HUMAN_INPUT_REASON)
            .unwrap();
        // Ensure a newer millisecond for the follow-up input on sibling session s2.
        std::thread::sleep(std::time::Duration::from_millis(15));
        let (second, _) = mgr
            .human_input_preempt(s2.session_id, WS_HUMAN_INPUT_REASON)
            .unwrap();
        assert!(
            second.last_activity_ms > first.last_activity_ms,
            "human_input_preempt must update last_activity_ms even when already Human"
        );
        // Fence epoch must NOT spuriously bump when already Human.
        assert_eq!(second.fence_epoch, first.fence_epoch);

        // At first.last_activity_ms + 5000, s2's newer input is still within idle_ms!
        assert_eq!(
            mgr.release_ws_human_if_idle_at(s1.session_id, 5_000, first.last_activity_ms + 5_000)
                .unwrap(),
            None
        );

        // Once 5000ms elapses after the second input, release succeeds.
        let released = mgr
            .release_ws_human_if_idle_at(s1.session_id, 5_000, second.last_activity_ms + 5_000)
            .unwrap()
            .expect("should release after latest activity + idle_ms");
        assert_eq!(released.owner, ControlOwner::Idle);
    }

    #[test]
    fn ws_human_idle_release_is_strictly_device_isolated() {
        let mgr = SessionManager::new();
        let dev_a = mgr.open_session("mock-android-01", true);
        let dev_b = mgr.open_session("mock-android-02", true);

        let (a_human, _) = mgr
            .human_input_preempt(dev_a.session_id, WS_HUMAN_INPUT_REASON)
            .unwrap();
        let (b_human, _) = mgr
            .human_input_preempt(dev_b.session_id, WS_HUMAN_INPUT_REASON)
            .unwrap();

        let far_future = a_human.last_activity_ms.max(b_human.last_activity_ms) + 10_000;
        let released_a = mgr
            .release_ws_human_if_idle_at(dev_a.session_id, 5_000, far_future)
            .unwrap()
            .expect("device A should release");
        assert_eq!(released_a.owner, ControlOwner::Idle);

        // Device B MUST remain Human until Device B itself is released!
        let b_still = mgr.get_session(dev_b.session_id).unwrap();
        assert!(matches!(
            b_still.owner,
            ControlOwner::Human { ref reason, .. } if reason == WS_HUMAN_INPUT_REASON
        ));
        assert_eq!(b_still.fence_epoch, b_human.fence_epoch);
    }

    #[test]
    fn sibling_session_opened_during_ws_human_input_preserves_auto_release() {
        let mgr = SessionManager::new();
        let s1 = mgr.open_session("mock-android-01", true);
        let (h1, _) = mgr
            .human_input_preempt(s1.session_id, WS_HUMAN_INPUT_REASON)
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(15));

        // Opening a sibling session while ws_human_input is active MUST still block AI,
        // AND must NOT poison the device into non-auto-releasable state or reset idle timer.
        let s2 = mgr.open_session("mock-android-01", true);
        assert!(matches!(
            s2.owner,
            ControlOwner::Human { ref reason, .. } if reason == WS_HUMAN_INPUT_REASON
        ));
        assert_eq!(s2.last_activity_ms, h1.last_activity_ms);
        assert_eq!(
            mgr.ai_acquire(s2.session_id, "ai-2").unwrap_err().code,
            ErrorCode::HumanControlActive
        );

        let released = mgr
            .release_ws_human_if_idle_at(s1.session_id, 5_000, h1.last_activity_ms + 5_000)
            .unwrap()
            .expect("device should still auto-release cleanly");
        assert_eq!(released.owner, ControlOwner::Idle);
        assert_eq!(
            mgr.get_session(s2.session_id).unwrap().owner,
            ControlOwner::Idle
        );
    }

    #[test]
    fn multi_ai_mutual_exclusion_on_same_device_and_same_session_reacquire() {
        let mgr = SessionManager::with_ai_lease_ttl_ms(30_000);
        let s1 = mgr.open_session("mock-android-01", true);
        let s2 = mgr.open_session("mock-android-01", true);

        let t0 = 1_000_000u64;
        let acq1 = mgr.ai_acquire_at(s1.session_id, "claude", t0).unwrap();
        assert_eq!(acq1.fence_epoch, 2);
        assert_eq!(
            mgr.ai_lease_expires_at_ms_at(s1.session_id, t0).unwrap(),
            Some(t0 + 30_000)
        );

        // Second AI session on the SAME device MUST be rejected while S1 holds an active lease.
        let err = mgr
            .ai_acquire_at(s2.session_id, "codex", t0 + 5_000)
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::LeaseRequired);
        assert!(
            err.message.contains("another AI session"),
            "unexpected error message: {}",
            err.message
        );

        // Same-session re-acquire refreshes TTL cleanly without conflicting with itself.
        let refreshed = mgr
            .ai_acquire_at(s1.session_id, "claude", t0 + 10_000)
            .unwrap();
        assert_eq!(refreshed.fence_epoch, 3);
        assert_eq!(
            mgr.ai_lease_expires_at_ms_at(s1.session_id, t0 + 10_000)
                .unwrap(),
            Some(t0 + 40_000)
        );
    }

    #[test]
    fn cross_device_ai_concurrency_is_allowed() {
        let mgr = SessionManager::with_ai_lease_ttl_ms(30_000);
        let phone = mgr.open_session("mock-android-01", true);
        let desktop = mgr.open_session("mock-desktop-01", true);

        let t0 = 2_000_000u64;
        let acq_phone = mgr.ai_acquire_at(phone.session_id, "agent-a", t0).unwrap();
        let acq_desktop = mgr
            .ai_acquire_at(desktop.session_id, "agent-b", t0 + 100)
            .unwrap();
        let lease_phone = match acq_phone.owner {
            ControlOwner::Ai { lease_id, .. } => lease_id,
            _ => panic!("expected AI owner"),
        };
        let lease_desktop = match acq_desktop.owner {
            ControlOwner::Ai { lease_id, .. } => lease_id,
            _ => panic!("expected AI owner"),
        };

        assert!(
            mgr.validate_ai_control_at(
                phone.session_id,
                lease_phone,
                acq_phone.fence_epoch,
                t0 + 200
            )
            .is_ok()
        );
        assert!(
            mgr.validate_ai_control_at(
                desktop.session_id,
                lease_desktop,
                acq_desktop.fence_epoch,
                t0 + 200
            )
            .is_ok()
        );
    }

    #[test]
    fn ai_lease_ttl_auto_expires_to_idle_and_unblocks_other_agents() {
        let mgr = SessionManager::with_ai_lease_ttl_ms(30_000);
        assert_eq!(mgr.ai_lease_ttl_ms(), 30_000);
        let s1 = mgr.open_session("mock-android-01", true);
        let s2 = mgr.open_session("mock-android-01", true);

        let t0 = 3_000_000u64;
        let acq1 = mgr.ai_acquire_at(s1.session_id, "crashed-ai", t0).unwrap();
        let lease1 = match acq1.owner {
            ControlOwner::Ai { lease_id, .. } => lease_id,
            _ => panic!("expected AI owner"),
        };
        assert_eq!(acq1.fence_epoch, 2);

        // Just before TTL expires -> still active and S2 still blocked.
        let before = mgr.get_session_at(s1.session_id, t0 + 29_999).unwrap();
        assert!(matches!(before.owner, ControlOwner::Ai { .. }));
        assert_eq!(
            mgr.ai_acquire_at(s2.session_id, "next-ai", t0 + 29_999)
                .unwrap_err()
                .code,
            ErrorCode::LeaseRequired
        );

        // At TTL expiration -> lazily transitions S1 to Idle and bumps fence_epoch.
        let expired = mgr.get_session_at(s1.session_id, t0 + 30_000).unwrap();
        assert_eq!(expired.owner, ControlOwner::Idle);
        assert_eq!(expired.fence_epoch, 3);
        assert_eq!(
            mgr.ai_lease_expires_at_ms_at(s1.session_id, t0 + 30_000)
                .unwrap(),
            None
        );

        // Old lease is now rejected with LeaseRequired.
        assert_eq!(
            mgr.validate_ai_control_at(s1.session_id, lease1, acq1.fence_epoch, t0 + 30_000)
                .unwrap_err()
                .code,
            ErrorCode::LeaseRequired
        );

        // S2 on the same device can now acquire cleanly!
        let acq2 = mgr
            .ai_acquire_at(s2.session_id, "next-ai", t0 + 30_001)
            .unwrap();
        assert!(matches!(acq2.owner, ControlOwner::Ai { .. }));
    }

    #[test]
    fn active_ai_action_refreshes_lease_ttl_mid_flight() {
        let mgr = SessionManager::with_ai_lease_ttl_ms(30_000);
        let s = mgr.open_session("mock-android-01", true);

        let t0 = 4_000_000u64;
        let acq = mgr.ai_acquire_at(s.session_id, "long-task-ai", t0).unwrap();
        let lease = match acq.owner {
            ControlOwner::Ai { lease_id, .. } => lease_id,
            _ => panic!("expected AI owner"),
        };

        // Action at t0 + 20s refreshes TTL to t0 + 50s.
        let v1 = mgr
            .validate_ai_control_at(s.session_id, lease, acq.fence_epoch, t0 + 20_000)
            .unwrap();
        assert_eq!(v1.fence_epoch, acq.fence_epoch);
        assert_eq!(
            mgr.ai_lease_expires_at_ms_at(s.session_id, t0 + 20_000)
                .unwrap(),
            Some(t0 + 50_000)
        );

        // At t0 + 40s (past original 30s TTL!) the lease is STILL active and refreshes to t0 + 70s.
        assert!(
            mgr.validate_ai_control_at(s.session_id, lease, acq.fence_epoch, t0 + 40_000)
                .is_ok()
        );
        assert_eq!(
            mgr.ai_lease_expires_at_ms_at(s.session_id, t0 + 40_000)
                .unwrap(),
            Some(t0 + 70_000)
        );

        // Once idle for 30s after the last action (at t0 + 70s), lease expires cleanly.
        let expired = mgr.get_session_at(s.session_id, t0 + 70_000).unwrap();
        assert_eq!(expired.owner, ControlOwner::Idle);
        assert_eq!(expired.fence_epoch, acq.fence_epoch + 1);
    }

    #[test]
    fn explicit_ai_release_bumps_fence_unblocks_peer_and_never_releases_human() {
        let mgr = SessionManager::with_ai_lease_ttl_ms(30_000);
        let s1 = mgr.open_session("mock-android-01", true);
        let s2 = mgr.open_session("mock-android-01", true);

        let acq1 = mgr.ai_acquire(s1.session_id, "agent-1").unwrap();
        let lease1 = match acq1.owner {
            ControlOwner::Ai { lease_id, .. } => lease_id,
            _ => panic!("expected AI owner"),
        };
        assert_eq!(acq1.fence_epoch, 2);

        // Explicit ai_release returns to Idle, bumps fence_epoch, and clears expiration.
        let released = mgr.ai_release(s1.session_id).unwrap();
        assert_eq!(released.owner, ControlOwner::Idle);
        assert_eq!(released.fence_epoch, 3);
        assert_eq!(mgr.ai_lease_expires_at_ms(s1.session_id).unwrap(), None);

        // Releasing again when already Idle is idempotent (does not bump fence).
        let released_again = mgr.ai_release(s1.session_id).unwrap();
        assert_eq!(released_again.owner, ControlOwner::Idle);
        assert_eq!(released_again.fence_epoch, 3);

        // Old lease cannot act after release.
        assert_eq!(
            mgr.validate_ai_control(s1.session_id, lease1, 2)
                .unwrap_err()
                .code,
            ErrorCode::LeaseRequired
        );

        // Sibling session S2 can acquire immediately after S1 released.
        let acq2 = mgr.ai_acquire(s2.session_id, "agent-2").unwrap();
        assert!(matches!(acq2.owner, ControlOwner::Ai { .. }));

        // Human 0ms preemption still wins unconditionally and clears AI lease TTL.
        let (preempted, was_ai) = mgr
            .human_input_preempt(s1.session_id, "manual_click")
            .unwrap();
        assert!(was_ai);
        assert!(matches!(preempted.owner, ControlOwner::Human { .. }));
        assert_eq!(mgr.ai_lease_expires_at_ms(s2.session_id).unwrap(), None);

        // AI release MUST fail closed while human control is active.
        assert_eq!(
            mgr.ai_release(s2.session_id).unwrap_err().code,
            ErrorCode::HumanControlActive
        );
    }
}
