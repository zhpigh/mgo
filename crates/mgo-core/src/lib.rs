use serde::{Deserialize, Serialize};
use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use thiserror::Error;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "action", content = "params", rename_all = "snake_case")]
pub enum Action {
    Tap { x: u32, y: u32 },
    Swipe { x1: u32, y1: u32, x2: u32, y2: u32 },
    InputText { text: String },
    PressKey { key: String },
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum Capability {
    ScreenStream,
    Touch,
    TextInput,
    KeyInput,
    UiTree,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lease {
    pub id: u64,
    pub fence: u64,
    pub expires: Instant,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Owner {
    None,
    Human,
    Ai,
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
    #[error("backend failed")]
    BackendFailed,
}
pub trait Backend: Send + Sync + 'static {
    fn capabilities(&self) -> Vec<Capability>;
    fn execute(&self, action: &Action, timeout: Duration) -> Result<(), ControlError>;
    fn cancel(&self) {}
}
struct State {
    owner: Owner,
    lease: Option<Lease>,
    queue: VecDeque<(Lease, Action)>,
    backend: Option<Arc<dyn Backend>>,
    online: bool,
    active: Arc<Mutex<()>>,
}
#[derive(Clone)]
pub struct Controller {
    state: Arc<Mutex<State>>,
    fence: Arc<AtomicU64>,
}
impl Controller {
    pub fn new(backend: Option<Arc<dyn Backend>>) -> Self {
        Self {
            state: Arc::new(Mutex::new(State {
                owner: Owner::None,
                lease: None,
                queue: VecDeque::new(),
                backend,
                online: true,
                active: Arc::new(Mutex::new(())),
            })),
            fence: Arc::new(AtomicU64::new(0)),
        }
    }
    pub fn acquire_ai(&self, ttl: Duration) -> Result<Lease, ControlError> {
        let mut s = self.state.lock().unwrap();
        if !s.online || s.backend.is_none() {
            return Err(ControlError::BackendUnavailable);
        }
        if s.owner == Owner::Human {
            return Err(ControlError::HumanOwnsControl);
        }
        if s.owner == Owner::Ai
            && let Some(l) = &s.lease
            && l.expires > Instant::now()
        {
            return Ok(l.clone());
        }
        let l = Lease {
            id: self.fence.fetch_add(1, Ordering::SeqCst) + 1,
            fence: self.fence.load(Ordering::SeqCst),
            expires: Instant::now() + ttl,
        };
        s.owner = Owner::Ai;
        s.lease = Some(l.clone());
        Ok(l)
    }
    pub fn take_over(&self) {
        let backend = {
            let mut s = self.state.lock().unwrap();
            self.fence.fetch_add(1, Ordering::SeqCst);
            s.queue.clear();
            s.owner = Owner::Human;
            s.lease = None;
            s.backend.clone()
        };
        if let Some(b) = backend {
            b.cancel();
        }
    }
    pub fn release_human(&self) {
        let mut s = self.state.lock().unwrap();
        if s.owner == Owner::Human {
            self.fence.fetch_add(1, Ordering::SeqCst);
            s.owner = Owner::None;
        }
    }
    pub fn release_ai(&self, lease: &Lease) -> Result<(), ControlError> {
        let mut s = self.state.lock().unwrap();
        Self::validate(&s, lease)?;
        s.owner = Owner::None;
        s.lease = None;
        s.queue.clear();
        Ok(())
    }
    fn validate(s: &State, l: &Lease) -> Result<(), ControlError> {
        if s.owner != Owner::Ai
            || l.expires <= Instant::now()
            || s.lease.as_ref().map(|x| x.fence) != Some(l.fence)
            || s.lease.as_ref().map(|x| x.id) != Some(l.id)
            || s.lease.as_ref().is_none_or(|x| x.expires <= Instant::now())
        {
            return Err(ControlError::InvalidLease);
        }
        Ok(())
    }
    pub fn submit(&self, lease: &Lease, action: Action) -> Result<(), ControlError> {
        let mut s = self.state.lock().unwrap();
        Self::validate(&s, lease)?;
        s.queue.push_back((lease.clone(), action));
        Ok(())
    }
    pub fn drain_one(&self, timeout: Duration) -> Result<bool, ControlError> {
        let _active = self.state.lock().unwrap().active.clone();
        let _active = _active.lock().unwrap();
        let (lease, action, backend) = {
            let mut s = self.state.lock().unwrap();
            let Some((l, a)) = s.queue.pop_front() else {
                return Ok(false);
            };
            Self::validate(&s, &l)?;
            (
                l,
                a,
                s.backend.clone().ok_or(ControlError::BackendUnavailable)?,
            )
        };
        let start = Instant::now();
        let result = backend.execute(&action, timeout);
        if result.is_ok() && start.elapsed() > timeout {
            backend.cancel();
            return Err(ControlError::Timeout);
        }
        result?;
        let s = self.state.lock().unwrap();
        Self::validate(&s, &lease)?;
        Ok(true)
    }
    pub fn disconnect(&self) {
        let b = {
            let mut s = self.state.lock().unwrap();
            s.online = false;
            s.queue.clear();
            s.lease = None;
            s.owner = Owner::None;
            self.fence.fetch_add(1, Ordering::SeqCst);
            s.backend.clone()
        };
        if let Some(b) = b {
            b.cancel()
        }
    }
    pub fn restart(&self, backend: Option<Arc<dyn Backend>>) {
        let mut s = self.state.lock().unwrap();
        s.queue.clear();
        s.lease = None;
        s.owner = Owner::None;
        s.backend = backend;
        s.online = true;
        self.fence.fetch_add(1, Ordering::SeqCst);
    }
    pub fn capabilities(&self) -> Vec<Capability> {
        self.state
            .lock()
            .unwrap()
            .backend
            .as_ref()
            .map_or(vec![], |b| b.capabilities())
    }
    pub fn queued(&self) -> usize {
        self.state.lock().unwrap().queue.len()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct Mock {
        n: AtomicUsize,
    }
    impl Backend for Mock {
        fn capabilities(&self) -> Vec<Capability> {
            vec![Capability::Touch]
        }
        fn execute(&self, _: &Action, _: Duration) -> Result<(), ControlError> {
            self.n.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }
    fn controller() -> (Controller, Arc<Mock>) {
        let b = Arc::new(Mock {
            n: AtomicUsize::new(0),
        });
        (Controller::new(Some(b.clone())), b)
    }
    #[test]
    fn takeover_fences_and_clears() {
        let (c, b) = controller();
        let l = c.acquire_ai(Duration::from_secs(5)).unwrap();
        c.submit(&l, Action::Tap { x: 1, y: 1 }).unwrap();
        c.take_over();
        assert_eq!(c.queued(), 0);
        assert_eq!(c.drain_one(Duration::from_secs(1)), Ok(false));
        assert_eq!(
            c.submit(&l, Action::Tap { x: 2, y: 2 }),
            Err(ControlError::InvalidLease)
        );
        assert_eq!(b.n.load(Ordering::SeqCst), 0);
        assert_eq!(
            c.acquire_ai(Duration::from_secs(1)),
            Err(ControlError::HumanOwnsControl)
        );
    }
    #[test]
    fn serialize_and_release() {
        let (c, b) = controller();
        let l = c.acquire_ai(Duration::from_secs(5)).unwrap();
        c.submit(&l, Action::Tap { x: 0, y: 0 }).unwrap();
        c.submit(&l, Action::Tap { x: 1, y: 1 }).unwrap();
        assert!(c.drain_one(Duration::from_secs(1)).unwrap());
        assert!(c.drain_one(Duration::from_secs(1)).unwrap());
        assert_eq!(b.n.load(Ordering::SeqCst), 2);
        c.release_ai(&l).unwrap();
        assert_eq!(
            c.submit(&l, Action::Tap { x: 3, y: 3 }),
            Err(ControlError::InvalidLease)
        );
    }
    #[test]
    fn restart_and_disconnect_invalidate() {
        let (c, _) = controller();
        let l = c.acquire_ai(Duration::from_secs(5)).unwrap();
        c.restart(None);
        assert_eq!(
            c.submit(&l, Action::Tap { x: 0, y: 0 }),
            Err(ControlError::InvalidLease)
        );
        assert_eq!(
            c.acquire_ai(Duration::from_secs(1)),
            Err(ControlError::BackendUnavailable)
        );
        c.disconnect();
    }
    #[test]
    fn expired_lease_rejected() {
        let (c, _) = controller();
        let l = c.acquire_ai(Duration::ZERO).unwrap();
        assert_eq!(
            c.submit(&l, Action::Tap { x: 0, y: 0 }),
            Err(ControlError::InvalidLease)
        );
    }
}
