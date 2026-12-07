use serde::{Deserialize, Serialize};
use std::{
    collections::VecDeque,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use thiserror::Error;

pub const MAX_LEASE_TTL_MS: u64 = 300_000;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "action", content = "params", rename_all = "snake_case")]
pub enum Action {
    Tap { x: u32, y: u32 },
    Swipe { x1: u32, y1: u32, x2: u32, y2: u32 },
    InputText { text: String },
    PressKey { key: String },
}

impl Action {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Tap { .. } => "tap",
            Self::Swipe { .. } => "swipe",
            Self::InputText { .. } => "input_text",
            Self::PressKey { .. } => "press_key",
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Capability {
    ScreenStream,
    MockObservation,
    Touch,
    TextInput,
    KeyInput,
    UiTree,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lease {
    pub id: u64,
    pub fence: u64,
    pub session_id: u64,
    pub actor_id: String,
    pub expires: Instant,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Owner {
    Idle,
    Human,
    Ai,
}

/// Backend-agnostic status of the device boundary.
///
/// The counters distinguish input attempts, input calls that returned `Ok`,
/// and calls that crossed the real transport boundary. Transport traffic and
/// attempts do not establish success. `input_reached_device` records successful
/// input at the transport boundary, not verified delivery to a physical device.
/// Within one snapshot the execution count and last action describe the same
/// set of successes:
/// `action_calls == 0` if and only if `last_action` is `None`.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct BackendStatus {
    pub name: String,
    pub transport: String,
    pub mock: bool,
    /// For the ADB backend, a connected target is present. This check does not
    /// exclude emulator serials, unlike the read-only `mgo_backend_android::detect()` probe.
    pub real_device: bool,
    pub online: bool,
    /// Input actions the backend executed successfully (the device-boundary
    /// call returned `Ok`). Same meaning for every backend. It never counts
    /// discovery, connection, pairing, reconnect, frame capture, UI-tree
    /// snapshots, shutdown, or an action that was refused or timed out.
    pub action_calls: u64,
    /// Every input action dispatched to the backend, including still-in-flight,
    /// refused, and timed-out attempts. An attempt never proves success.
    pub action_attempts: u64,
    /// Calls that crossed the real transport boundary, whatever their purpose
    /// or outcome. Always `0` on a backend with no real transport.
    pub real_transport_calls: u64,
    /// The most recent successfully executed action kind, or `None` when no
    /// action has executed. A refused or timed-out attempt does not set it.
    pub last_action: Option<String>,
    /// `true` once an input call at the transport boundary returns `Ok`.
    /// Always `false` for a mock backend. This flag is cumulative over the
    /// backend's lifetime: it does not describe a particular action or the
    /// currently connected target after a device switch.
    ///
    /// ADB observes the local adb client's exit status. The transport does not
    /// establish that a remote exit-status protocol is in use, so this flag
    /// cannot distinguish a remote command failure from success. It also does
    /// not distinguish a physical device from an emulator or other emulated
    /// target.
    ///
    /// A device report must not cite this flag as proof of a UI effect. Only
    /// an observation of device state can establish that the action took effect.
    pub input_reached_device: bool,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct LeaseStatus {
    pub id: u64,
    pub fence: u64,
    pub session_id: u64,
    pub actor_id: String,
    pub ttl_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DrainOutcome {
    NotQueued,
    Executed { lease_valid: bool },
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ControllerStatus {
    pub session_id: u64,
    pub owner: Owner,
    pub paused: bool,
    pub online: bool,
    pub queued: usize,
    pub lease: Option<LeaseStatus>,
    pub capabilities: Vec<Capability>,
    pub backend: Option<BackendStatus>,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ControlError {
    #[error("lease missing, expired, or fenced")]
    InvalidLease,
    #[error("human owns control")]
    HumanOwnsControl,
    #[error("backend unavailable")]
    BackendUnavailable,
    #[error("backend action timed out")]
    Timeout,
    #[error("action deadline expired before execution")]
    DeadlineExceeded,
    #[error("backend failed")]
    BackendFailed,
    #[error("backend disconnected")]
    Disconnected,
    #[error("session is paused")]
    Paused,
    #[error("invalid action or timeout")]
    InvalidAction,
    #[error("lease belongs to a different actor")]
    ActorMismatch,
}

pub trait Backend: Send + Sync + 'static {
    fn capabilities(&self) -> Vec<Capability>;
    fn status(&self) -> BackendStatus;
    fn execute(&self, action: &Action, timeout: Duration) -> Result<(), ControlError>;
    fn cancel(&self) {}
    fn reconnect(&self) -> Result<(), ControlError> {
        Ok(())
    }
}

struct QueuedAction {
    id: u64,
    lease: Lease,
    action: Action,
}

struct SerializedExecutor {
    busy: Mutex<bool>,
    available: Condvar,
}

struct ActiveGuard<'a> {
    executor: &'a SerializedExecutor,
}

impl Drop for ActiveGuard<'_> {
    fn drop(&mut self) {
        let mut busy = self.executor.busy.lock().unwrap();
        *busy = false;
        self.executor.available.notify_one();
    }
}

fn acquire_active(executor: &SerializedExecutor, deadline: Instant) -> Option<ActiveGuard<'_>> {
    let mut busy = executor.busy.lock().unwrap();
    loop {
        let now = Instant::now();
        if now >= deadline {
            if !*busy {
                executor.available.notify_one();
            }
            return None;
        }
        if !*busy {
            *busy = true;
            drop(busy);
            return Some(ActiveGuard { executor });
        }
        let (next, _) = executor
            .available
            .wait_timeout(busy, deadline.saturating_duration_since(now))
            .unwrap();
        busy = next;
    }
}

struct State {
    owner: Owner,
    paused: bool,
    lease: Option<Lease>,
    queue: VecDeque<QueuedAction>,
    backend: Option<Arc<dyn Backend>>,
    online: bool,
    executor: Arc<SerializedExecutor>,
}

#[derive(Clone)]
pub struct Controller {
    state: Arc<Mutex<State>>,
    fence: Arc<AtomicU64>,
    lease_id: Arc<AtomicU64>,
    queue_id: Arc<AtomicU64>,
    session_id: u64,
}

impl Controller {
    pub fn new(backend: Option<Arc<dyn Backend>>) -> Self {
        let session_id = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(1)
            ^ (u64::from(std::process::id()) << 32);
        Self {
            state: Arc::new(Mutex::new(State {
                owner: Owner::Idle,
                paused: false,
                lease: None,
                queue: VecDeque::new(),
                backend,
                online: true,
                executor: Arc::new(SerializedExecutor {
                    busy: Mutex::new(false),
                    available: Condvar::new(),
                }),
            })),
            fence: Arc::new(AtomicU64::new(0)),
            lease_id: Arc::new(AtomicU64::new(0)),
            queue_id: Arc::new(AtomicU64::new(0)),
            session_id,
        }
    }

    pub fn session_id(&self) -> u64 {
        self.session_id
    }

    pub fn acquire_ai(&self, ttl: Duration, actor_id: &str) -> Result<Lease, ControlError> {
        if ttl.is_zero() || ttl > Duration::from_millis(MAX_LEASE_TTL_MS) {
            return Err(ControlError::InvalidAction);
        }
        let expires = Instant::now()
            .checked_add(ttl)
            .ok_or(ControlError::InvalidAction)?;
        let mut s = self.state.lock().unwrap();
        if s.paused {
            return Err(ControlError::Paused);
        }
        if !s.online {
            return Err(ControlError::Disconnected);
        }
        let backend = s.backend.clone().ok_or(ControlError::BackendUnavailable)?;
        if !backend.status().online {
            return Err(ControlError::Disconnected);
        }
        if s.owner == Owner::Human {
            return Err(ControlError::HumanOwnsControl);
        }
        if s.owner == Owner::Ai
            && let Some(l) = &s.lease
            && l.expires > Instant::now()
        {
            return if l.actor_id == actor_id {
                Ok(l.clone())
            } else {
                Err(ControlError::ActorMismatch)
            };
        }
        let fence = self.fence.fetch_add(1, Ordering::SeqCst) + 1;
        let id = self.lease_id.fetch_add(1, Ordering::SeqCst) + 1;
        let lease = Lease {
            id,
            fence,
            session_id: self.session_id,
            actor_id: actor_id.to_string(),
            expires,
        };
        s.owner = Owner::Ai;
        s.lease = Some(lease.clone());
        Ok(lease)
    }

    pub fn take_over(&self) {
        let backend = {
            let mut s = self.state.lock().unwrap();
            self.fence.fetch_add(1, Ordering::SeqCst);
            s.queue.clear();
            s.owner = Owner::Human;
            s.paused = false;
            s.lease = None;
            s.backend.clone()
        };
        if let Some(backend) = backend {
            backend.cancel();
        }
    }

    pub fn release_human(&self) {
        let mut s = self.state.lock().unwrap();
        if s.owner == Owner::Human {
            self.fence.fetch_add(1, Ordering::SeqCst);
            s.owner = Owner::Idle;
        }
    }

    pub fn pause(&self) {
        let backend = {
            let mut s = self.state.lock().unwrap();
            self.fence.fetch_add(1, Ordering::SeqCst);
            s.queue.clear();
            s.owner = Owner::Idle;
            s.paused = true;
            s.lease = None;
            s.backend.clone()
        };
        if let Some(backend) = backend {
            backend.cancel();
        }
    }

    pub fn resume(&self) {
        let mut s = self.state.lock().unwrap();
        if s.paused {
            s.paused = false;
        }
    }

    pub fn release_ai(&self, lease: &Lease) -> Result<(), ControlError> {
        let mut s = self.state.lock().unwrap();
        Self::validate(&s, lease)?;
        self.fence.fetch_add(1, Ordering::SeqCst);
        s.owner = Owner::Idle;
        s.lease = None;
        s.queue.clear();
        Ok(())
    }

    fn validate(s: &State, lease: &Lease) -> Result<(), ControlError> {
        if s.owner != Owner::Ai
            || lease.expires <= Instant::now()
            || lease.session_id != s.lease.as_ref().map(|l| l.session_id).unwrap_or(0)
            || s.lease.as_ref().map(|l| l.fence) != Some(lease.fence)
            || s.lease.as_ref().map(|l| l.id) != Some(lease.id)
            || s.lease.as_ref().is_none_or(|l| l.expires <= Instant::now())
        {
            return Err(ControlError::InvalidLease);
        }
        Ok(())
    }

    pub fn submit(&self, lease: &Lease, action: Action) -> Result<(), ControlError> {
        self.submit_correlated(lease, action).map(|_| ())
    }

    /// Enqueue an action with a stable request identifier so concurrent callers drain only
    /// the action they submitted, even if another request reaches the executor first.
    pub fn submit_correlated(&self, lease: &Lease, action: Action) -> Result<u64, ControlError> {
        let mut s = self.state.lock().unwrap();
        if s.paused {
            return Err(ControlError::Paused);
        }
        if !s.online {
            return Err(ControlError::Disconnected);
        }
        Self::validate(&s, lease)?;
        let id = self.queue_id.fetch_add(1, Ordering::SeqCst).wrapping_add(1);
        s.queue.push_back(QueuedAction {
            id,
            lease: lease.clone(),
            action,
        });
        Ok(id)
    }

    pub fn drain_one(&self, timeout: Duration) -> Result<DrainOutcome, ControlError> {
        self.drain_matching(None, timeout)
    }

    pub fn drain_correlated(
        &self,
        request_id: u64,
        timeout: Duration,
    ) -> Result<DrainOutcome, ControlError> {
        self.drain_matching(Some(request_id), timeout)
    }

    fn drain_matching(
        &self,
        request_id: Option<u64>,
        timeout: Duration,
    ) -> Result<DrainOutcome, ControlError> {
        let deadline = Instant::now()
            .checked_add(timeout)
            .ok_or(ControlError::InvalidAction)?;
        let executor = self.state.lock().unwrap().executor.clone();
        let _active = match acquire_active(&executor, deadline) {
            Some(active) => active,
            None => {
                if let Some(id) = request_id {
                    let mut s = self.state.lock().unwrap();
                    if let Some(index) = s.queue.iter().position(|queued| queued.id == id) {
                        s.queue.remove(index);
                    }
                }
                return Err(ControlError::DeadlineExceeded);
            }
        };
        let (lease, action, backend) = {
            let mut s = self.state.lock().unwrap();
            let index = match request_id {
                Some(id) => s.queue.iter().position(|queued| queued.id == id),
                None => (!s.queue.is_empty()).then_some(0),
            };
            let Some(index) = index else {
                return Ok(DrainOutcome::NotQueued);
            };
            let queued = s.queue.remove(index).unwrap();
            Self::validate(&s, &queued.lease)?;
            (
                queued.lease,
                queued.action,
                s.backend.clone().ok_or(ControlError::BackendUnavailable)?,
            )
        };
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(ControlError::DeadlineExceeded);
        }
        let result = backend.execute(&action, remaining);
        if matches!(result, Err(ControlError::Disconnected)) {
            self.disconnect();
        }
        if result.is_ok() && Instant::now() >= deadline {
            backend.cancel();
            return Err(ControlError::Timeout);
        }
        result?;
        let s = self.state.lock().unwrap();
        Ok(DrainOutcome::Executed {
            lease_valid: Self::validate(&s, &lease).is_ok(),
        })
    }

    /// Human input uses the same backend boundary as AI input, but has no lease.
    /// It fences and clears AI work before waiting for the serialized executor.
    pub fn human_input(&self, action: Action, timeout: Duration) -> Result<(), ControlError> {
        let deadline = Instant::now()
            .checked_add(timeout)
            .ok_or(ControlError::InvalidAction)?;
        let backend = {
            let mut s = self.state.lock().unwrap();
            if !s.online {
                return Err(ControlError::Disconnected);
            }
            let backend = s.backend.clone().ok_or(ControlError::BackendUnavailable)?;
            self.fence.fetch_add(1, Ordering::SeqCst);
            s.queue.clear();
            s.owner = Owner::Human;
            s.paused = false;
            s.lease = None;
            backend
        };
        backend.cancel();
        let executor = self.state.lock().unwrap().executor.clone();
        let _active = acquire_active(&executor, deadline).ok_or(ControlError::DeadlineExceeded)?;
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(ControlError::DeadlineExceeded);
        }
        let result = backend.execute(&action, remaining);
        if matches!(result, Err(ControlError::Disconnected)) {
            self.disconnect();
        }
        if result.is_ok() && Instant::now() >= deadline {
            backend.cancel();
            return Err(ControlError::Timeout);
        }
        result
    }

    pub fn disconnect(&self) {
        let backend = {
            let mut s = self.state.lock().unwrap();
            self.fence.fetch_add(1, Ordering::SeqCst);
            s.queue.clear();
            s.lease = None;
            s.owner = Owner::Idle;
            s.online = false;
            s.backend.clone()
        };
        if let Some(backend) = backend {
            backend.cancel();
        }
    }

    pub fn reconnect(&self) -> Result<(), ControlError> {
        let backend = {
            let s = self.state.lock().unwrap();
            s.backend.clone().ok_or(ControlError::BackendUnavailable)?
        };
        backend.reconnect()?;
        let mut s = self.state.lock().unwrap();
        self.fence.fetch_add(1, Ordering::SeqCst);
        s.queue.clear();
        s.lease = None;
        s.owner = Owner::Idle;
        s.paused = false;
        s.online = true;
        Ok(())
    }

    pub fn restart(&self, backend: Option<Arc<dyn Backend>>) {
        let old = {
            let mut s = self.state.lock().unwrap();
            self.fence.fetch_add(1, Ordering::SeqCst);
            s.queue.clear();
            s.lease = None;
            s.owner = Owner::Idle;
            s.paused = false;
            s.online = true;
            std::mem::replace(&mut s.backend, backend)
        };
        if let Some(old) = old {
            old.cancel();
        }
    }

    pub fn capabilities(&self) -> Vec<Capability> {
        self.state
            .lock()
            .unwrap()
            .backend
            .as_ref()
            .map_or_else(Vec::new, |backend| backend.capabilities())
    }

    pub fn backend_status(&self) -> Option<BackendStatus> {
        self.state
            .lock()
            .unwrap()
            .backend
            .as_ref()
            .map(|backend| backend.status())
    }

    pub fn status(&self) -> ControllerStatus {
        let s = self.state.lock().unwrap();
        let backend = s.backend.as_ref().map(|backend| backend.status());
        let online = s.online && backend.as_ref().is_none_or(|status| status.online);
        let lease = s.lease.as_ref().map(|lease| LeaseStatus {
            id: lease.id,
            fence: lease.fence,
            session_id: lease.session_id,
            actor_id: lease.actor_id.clone(),
            ttl_ms: lease
                .expires
                .saturating_duration_since(Instant::now())
                .as_millis() as u64,
        });
        ControllerStatus {
            session_id: self.session_id,
            owner: s.owner,
            paused: s.paused,
            online,
            queued: s.queue.len(),
            lease,
            capabilities: s
                .backend
                .as_ref()
                .map_or_else(Vec::new, |backend| backend.capabilities()),
            backend,
        }
    }

    pub fn queued(&self) -> usize {
        self.state.lock().unwrap().queue.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Condvar, atomic::AtomicBool, mpsc};

    struct CountingBackend {
        attempts: AtomicU64,
        online: AtomicBool,
        actions: Mutex<Vec<Action>>,
    }

    impl CountingBackend {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                attempts: AtomicU64::new(0),
                online: AtomicBool::new(true),
                actions: Mutex::new(Vec::new()),
            })
        }
    }

    impl Backend for CountingBackend {
        fn capabilities(&self) -> Vec<Capability> {
            vec![Capability::Touch, Capability::MockObservation]
        }
        fn status(&self) -> BackendStatus {
            let actions = self.actions.lock().unwrap();
            BackendStatus {
                name: "counting-mock".into(),
                transport: "mock-contract".into(),
                mock: true,
                real_device: false,
                online: self.online.load(Ordering::SeqCst),
                action_calls: actions.len() as u64,
                action_attempts: self.attempts.load(Ordering::SeqCst),
                real_transport_calls: 0,
                last_action: actions.last().map(|action| action.kind().into()),
                input_reached_device: false,
            }
        }
        fn execute(&self, action: &Action, _: Duration) -> Result<(), ControlError> {
            self.attempts.fetch_add(1, Ordering::SeqCst);
            self.actions.lock().unwrap().push(action.clone());
            Ok(())
        }
        fn reconnect(&self) -> Result<(), ControlError> {
            self.online.store(true, Ordering::SeqCst);
            Ok(())
        }
    }

    struct BlockingBackend {
        attempts: AtomicU64,
        executed: Mutex<(u64, Option<String>)>,
        started: mpsc::Sender<()>,
        gate: Arc<(Mutex<bool>, Condvar)>,
    }

    impl Backend for BlockingBackend {
        fn capabilities(&self) -> Vec<Capability> {
            vec![Capability::Touch]
        }
        fn status(&self) -> BackendStatus {
            let executed = self.executed.lock().unwrap();
            BackendStatus {
                name: "blocking-mock".into(),
                transport: "mock-contract".into(),
                mock: true,
                real_device: false,
                online: true,
                action_calls: executed.0,
                action_attempts: self.attempts.load(Ordering::SeqCst),
                real_transport_calls: 0,
                last_action: executed.1.clone(),
                input_reached_device: false,
            }
        }
        fn execute(&self, action: &Action, _: Duration) -> Result<(), ControlError> {
            self.attempts.fetch_add(1, Ordering::SeqCst);
            self.started.send(()).unwrap();
            let (lock, cv) = &*self.gate;
            let mut released = lock.lock().unwrap();
            while !*released {
                released = cv.wait(released).unwrap();
            }
            let mut executed = self.executed.lock().unwrap();
            executed.0 += 1;
            executed.1 = Some(action.kind().into());
            Ok(())
        }
        fn cancel(&self) {
            let (lock, cv) = &*self.gate;
            let mut released = lock.lock().unwrap();
            *released = true;
            cv.notify_all();
        }
    }

    fn controller() -> (Controller, Arc<CountingBackend>) {
        let backend = CountingBackend::new();
        (Controller::new(Some(backend.clone())), backend)
    }

    fn tap(x: u32) -> Action {
        Action::Tap { x, y: 1 }
    }

    #[test]
    fn takeover_fences_and_clears_queued_actions() {
        let (core, backend) = controller();
        let lease = core
            .acquire_ai(Duration::from_secs(5), "test-actor")
            .unwrap();
        core.submit(&lease, tap(1)).unwrap();
        core.take_over();
        assert_eq!(core.queued(), 0);
        assert_eq!(
            core.drain_one(Duration::from_secs(1)),
            Ok(DrainOutcome::NotQueued)
        );
        assert_eq!(core.submit(&lease, tap(2)), Err(ControlError::InvalidLease));
        let status = backend.status();
        assert_eq!(status.action_calls, 0);
        assert_eq!(status.action_attempts, 0);
        assert_eq!(
            core.acquire_ai(Duration::from_secs(1), "test-actor"),
            Err(ControlError::HumanOwnsControl)
        );
    }

    #[test]
    fn serialize_release_and_late_fencing() {
        let (core, backend) = controller();
        let old = core
            .acquire_ai(Duration::from_secs(5), "test-actor")
            .unwrap();
        core.submit(&old, tap(0)).unwrap();
        core.submit(&old, tap(1)).unwrap();
        assert_eq!(
            core.drain_one(Duration::from_secs(1)).unwrap(),
            DrainOutcome::Executed { lease_valid: true }
        );
        assert_eq!(
            core.drain_one(Duration::from_secs(1)).unwrap(),
            DrainOutcome::Executed { lease_valid: true }
        );
        let status = backend.status();
        assert_eq!(status.action_calls, 2);
        assert_eq!(status.action_attempts, 2);
        assert_eq!(status.last_action.as_deref(), Some("tap"));
        core.release_ai(&old).unwrap();
        let new = core
            .acquire_ai(Duration::from_secs(5), "test-actor")
            .unwrap();
        assert_ne!(old.fence, new.fence);
        assert_ne!(old.id, new.id);
        assert_ne!(
            new.id, new.fence,
            "lease ID and fencing token are independent"
        );
        assert_eq!(core.submit(&old, tap(3)), Err(ControlError::InvalidLease));
        assert_eq!(core.submit(&new, tap(4)), Ok(()));
        assert_eq!(
            core.drain_one(Duration::from_secs(1)).unwrap(),
            DrainOutcome::Executed { lease_valid: true }
        );
    }

    #[test]
    fn correlated_requests_drain_only_their_own_actions() {
        let (core, backend) = controller();
        let lease = core
            .acquire_ai(Duration::from_secs(5), "test-actor")
            .unwrap();
        let first_action = tap(1);
        let second_action = Action::Swipe {
            x1: 10,
            y1: 20,
            x2: 30,
            y2: 40,
        };
        let first_id = core
            .submit_correlated(&lease, first_action.clone())
            .unwrap();
        let second_id = core
            .submit_correlated(&lease, second_action.clone())
            .unwrap();
        assert_ne!(first_id, second_id);

        assert_eq!(
            core.drain_correlated(second_id, Duration::from_secs(1)),
            Ok(DrainOutcome::Executed { lease_valid: true })
        );
        assert_eq!(
            core.drain_correlated(first_id, Duration::from_secs(1)),
            Ok(DrainOutcome::Executed { lease_valid: true })
        );
        assert_eq!(
            *backend.actions.lock().unwrap(),
            vec![second_action, first_action]
        );
        assert_eq!(
            core.drain_correlated(second_id, Duration::from_secs(1)),
            Ok(DrainOutcome::NotQueued)
        );
    }

    #[test]
    fn queued_action_deadline_expires_without_execution() {
        let (started_tx, started_rx) = mpsc::channel();
        let backend = Arc::new(BlockingBackend {
            attempts: AtomicU64::new(0),
            executed: Mutex::default(),
            started: started_tx,
            gate: Arc::new((Mutex::new(false), Condvar::new())),
        });
        let core = Controller::new(Some(backend.clone()));
        let lease = core
            .acquire_ai(Duration::from_secs(5), "test-actor")
            .unwrap();
        let first_id = core.submit_correlated(&lease, tap(1)).unwrap();
        let worker = {
            let core = core.clone();
            std::thread::spawn(move || core.drain_correlated(first_id, Duration::from_secs(5)))
        };
        started_rx.recv_timeout(Duration::from_secs(1)).unwrap();

        let second_id = core.submit_correlated(&lease, tap(2)).unwrap();
        let started = Instant::now();
        assert_eq!(
            core.drain_correlated(second_id, Duration::from_millis(50)),
            Err(ControlError::DeadlineExceeded)
        );
        assert!(started.elapsed() >= Duration::from_millis(40));
        assert!(started.elapsed() < Duration::from_secs(2));
        assert_eq!(core.queued(), 0);
        let in_flight = backend.status();

        {
            let (lock, cv) = &*backend.gate;
            let mut released = lock.lock().unwrap();
            *released = true;
            cv.notify_all();
        }
        assert_eq!(
            worker.join().unwrap(),
            Ok(DrainOutcome::Executed { lease_valid: true })
        );
        assert_eq!(in_flight.action_attempts, 1); // Only the first action dispatched.
        assert_eq!(in_flight.action_calls, 0); // It has not completed yet.
        assert_eq!(in_flight.last_action, None);
        let completed = backend.status();
        assert_eq!(completed.action_attempts, 1);
        assert_eq!(completed.action_calls, 1);
        assert_eq!(completed.last_action.as_deref(), Some("tap"));
        assert!(!completed.input_reached_device);
        assert_eq!(
            core.drain_correlated(second_id, Duration::from_secs(1)),
            Ok(DrainOutcome::NotQueued)
        );
    }

    #[test]
    fn expired_lease_is_rejected() {
        let (core, _) = controller();
        let mut lease = core
            .acquire_ai(Duration::from_secs(5), "test-actor")
            .unwrap();
        lease.expires = Instant::now() - Duration::from_secs(1);
        assert_eq!(core.submit(&lease, tap(0)), Err(ControlError::InvalidLease));
    }

    #[test]
    fn lease_ttl_bounds_are_enforced_without_state_change() {
        let (core, _) = controller();
        for ttl in [
            Duration::ZERO,
            Duration::from_millis(MAX_LEASE_TTL_MS + 1),
            Duration::from_millis(u64::MAX),
        ] {
            assert_eq!(
                core.acquire_ai(ttl, "test-actor"),
                Err(ControlError::InvalidAction)
            );
        }
        let status = core.status();
        assert_eq!(status.owner, Owner::Idle);
        assert!(status.lease.is_none());
    }

    #[test]
    fn lease_ttl_accepts_exact_maximum() {
        let (core, _) = controller();
        let before = Instant::now();
        let lease = core
            .acquire_ai(Duration::from_millis(MAX_LEASE_TTL_MS), "test-actor")
            .unwrap();
        assert!(lease.expires >= before + Duration::from_millis(MAX_LEASE_TTL_MS));
        assert!(lease.expires <= Instant::now() + Duration::from_millis(MAX_LEASE_TTL_MS));
        let status = core.status();
        assert_eq!(status.owner, Owner::Ai);
        let ttl_ms = status.lease.unwrap().ttl_ms;
        assert!(ttl_ms <= MAX_LEASE_TTL_MS);
        assert!(ttl_ms > MAX_LEASE_TTL_MS - 1_000);
    }

    #[test]
    fn actor_identity_is_carried_and_reuse_is_actor_scoped() {
        let (core, _) = controller();
        let lease = core.acquire_ai(Duration::from_secs(5), "actor-a").unwrap();
        assert_eq!(lease.actor_id, "actor-a");
        assert_eq!(
            core.acquire_ai(Duration::from_secs(5), "actor-a").unwrap(),
            lease
        );
        assert_eq!(
            core.acquire_ai(Duration::from_secs(5), "actor-b"),
            Err(ControlError::ActorMismatch)
        );
        assert_eq!(core.status().lease.unwrap().actor_id, "actor-a");
    }

    #[test]
    fn expiry_during_execution_reports_side_effect_and_invalid_lease_separately() {
        let (started_tx, started_rx) = mpsc::channel();
        let backend = Arc::new(BlockingBackend {
            attempts: AtomicU64::new(0),
            executed: Mutex::default(),
            started: started_tx,
            gate: Arc::new((Mutex::new(false), Condvar::new())),
        });
        let core = Controller::new(Some(backend.clone()));
        let lease = core
            .acquire_ai(Duration::from_millis(50), "test-actor")
            .unwrap();
        core.submit(&lease, tap(1)).unwrap();
        let worker = {
            let core = core.clone();
            std::thread::spawn(move || core.drain_one(Duration::from_secs(1)))
        };
        started_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        let until_expiry = lease.expires.saturating_duration_since(Instant::now());
        std::thread::sleep(until_expiry + Duration::from_millis(5));
        {
            let (lock, cv) = &*backend.gate;
            let mut released = lock.lock().unwrap();
            *released = true;
            cv.notify_all();
        }
        assert_eq!(
            worker.join().unwrap(),
            Ok(DrainOutcome::Executed { lease_valid: false })
        );
        let status = backend.status();
        assert_eq!(status.action_calls, 1);
        assert_eq!(status.action_attempts, 1);
    }

    #[test]
    fn pause_invalidates_queued_actions_and_blocks_ai() {
        let (core, backend) = controller();
        let lease = core
            .acquire_ai(Duration::from_secs(5), "test-actor")
            .unwrap();
        core.submit(&lease, tap(1)).unwrap();
        core.pause();
        assert!(core.status().paused);
        assert_eq!(core.queued(), 0);
        assert_eq!(
            core.acquire_ai(Duration::from_secs(1), "test-actor"),
            Err(ControlError::Paused)
        );
        let status = backend.status();
        assert_eq!(status.action_calls, 0);
        assert_eq!(status.action_attempts, 0);
        core.resume();
        assert!(!core.status().paused);
    }

    #[test]
    fn takeover_race_invalidates_active_result() {
        let (started_tx, started_rx) = mpsc::channel();
        let backend = Arc::new(BlockingBackend {
            attempts: AtomicU64::new(0),
            executed: Mutex::default(),
            started: started_tx,
            gate: Arc::new((Mutex::new(false), Condvar::new())),
        });
        let core = Controller::new(Some(backend.clone()));
        let lease = core
            .acquire_ai(Duration::from_secs(5), "test-actor")
            .unwrap();
        core.submit(&lease, tap(1)).unwrap();
        let worker = {
            let core = core.clone();
            std::thread::spawn(move || core.drain_one(Duration::from_secs(5)))
        };
        started_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        core.take_over();
        assert_eq!(
            worker.join().unwrap(),
            Ok(DrainOutcome::Executed { lease_valid: false }),
            "the backend call finished, but lease invalidation must be reported separately"
        );
        let status = backend.status();
        assert_eq!(status.action_calls, 1);
        assert_eq!(status.action_attempts, 1);
    }

    #[test]
    fn disconnect_and_reconnect_invalidate_leases() {
        let (core, backend) = controller();
        let lease = core
            .acquire_ai(Duration::from_secs(5), "test-actor")
            .unwrap();
        core.disconnect();
        assert!(!core.status().online);
        assert_eq!(core.submit(&lease, tap(1)), Err(ControlError::Disconnected));
        core.reconnect().unwrap();
        assert!(core.status().online);
        assert_eq!(core.submit(&lease, tap(1)), Err(ControlError::InvalidLease));
        backend.online.store(false, Ordering::SeqCst);
        assert_eq!(
            core.acquire_ai(Duration::from_secs(1), "test-actor"),
            Err(ControlError::Disconnected)
        );
    }

    #[test]
    fn restart_invalidates_old_session_and_accepts_new_backend() {
        let (core, _) = controller();
        let old = core
            .acquire_ai(Duration::from_secs(5), "test-actor")
            .unwrap();
        let replacement = CountingBackend::new();
        core.restart(Some(replacement.clone()));
        assert_eq!(core.submit(&old, tap(1)), Err(ControlError::InvalidLease));
        let new = core
            .acquire_ai(Duration::from_secs(5), "test-actor")
            .unwrap();
        assert_eq!(
            old.session_id, new.session_id,
            "in-process restart keeps session identity"
        );
        core.submit(&new, tap(2)).unwrap();
        assert_eq!(
            core.drain_one(Duration::from_secs(1)).unwrap(),
            DrainOutcome::Executed { lease_valid: true }
        );
        let status = replacement.status();
        assert_eq!(status.action_calls, 1);
        assert_eq!(status.action_attempts, 1);
    }

    #[test]
    fn human_input_uses_backend_and_invalidates_ai() {
        let (core, backend) = controller();
        let lease = core
            .acquire_ai(Duration::from_secs(5), "test-actor")
            .unwrap();
        core.submit(&lease, tap(1)).unwrap();
        core.human_input(tap(9), Duration::from_secs(1)).unwrap();
        assert_eq!(core.status().owner, Owner::Human);
        assert_eq!(core.queued(), 0);
        assert_eq!(core.submit(&lease, tap(2)), Err(ControlError::InvalidLease));
        let status = backend.status();
        assert_eq!(status.action_calls, 1);
        assert_eq!(status.action_attempts, 1);
    }
}

pub mod peer_ports;
pub mod phase1;
