use mgo_core::{
    Action, Capability, ControlError, Controller, DrainOutcome, Lease, MAX_LEASE_TTL_MS,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::time::Duration;

const LOCAL_DEVICE_ID: &str = "local";
const DEFAULT_TIMEOUT_MS: u64 = 2_000;
const MAX_TIMEOUT_MS: u64 = 10_000;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    ListDevices,
    AcquireLease {
        device_id: String,
        ttl_ms: u64,
        actor_id: String,
    },
    ReleaseLease {
        device_id: String,
        lease_id: u64,
        fence: u64,
        session_id: u64,
    },
    TakeOver {
        device_id: String,
    },
    ReleaseHuman {
        device_id: String,
    },
    Pause {
        device_id: String,
    },
    Resume {
        device_id: String,
    },
    Reconnect {
        device_id: String,
    },
    HumanInput {
        device_id: String,
        action: Action,
        #[serde(default = "default_timeout_ms")]
        timeout_ms: u64,
    },
    Execute {
        device_id: String,
        lease_id: u64,
        fence: u64,
        session_id: u64,
        action: Action,
        #[serde(default = "default_timeout_ms")]
        timeout_ms: u64,
    },
    GetStatus {
        device_id: String,
    },
    GetBackend {
        device_id: String,
    },
}

fn default_timeout_ms() -> u64 {
    DEFAULT_TIMEOUT_MS
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Response {
    pub ok: bool,
    pub data: Value,
}

impl Response {
    pub fn data(data: Value) -> Self {
        Self { ok: true, data }
    }

    pub fn error(code: &str) -> Self {
        Self {
            ok: false,
            data: json!({"error":{"code":code}}),
        }
    }
}

fn error_for(error: ControlError) -> Response {
    let code = match &error {
        ControlError::InvalidLease => "invalid_lease",
        ControlError::HumanOwnsControl => "human_owns_control",
        ControlError::BackendUnavailable => "backend_unavailable",
        ControlError::Timeout => "backend_timeout",
        ControlError::DeadlineExceeded => "action_deadline_exceeded",
        ControlError::BackendFailed => "backend_error",
        ControlError::Disconnected => "backend_disconnected",
        ControlError::Paused => "paused",
        ControlError::InvalidAction => "invalid_action",
        ControlError::ActorMismatch => "actor_mismatch",
    };
    let mut response = Response::error(code);
    if matches!(&error, ControlError::DeadlineExceeded) {
        response.data["executed"] = json!(false);
    }
    response
}

fn timeout(value: u64) -> Result<Duration, Response> {
    if value == 0 || value > MAX_TIMEOUT_MS {
        return Err(Response::error("invalid_action"));
    }
    Ok(Duration::from_millis(value))
}

fn lease(lease_id: u64, fence: u64, session_id: u64) -> Lease {
    Lease {
        id: lease_id,
        fence,
        session_id,
        actor_id: String::new(),
        // Validation compares against the live lease; this placeholder is never trusted.
        expires: std::time::Instant::now() + Duration::from_secs(86_400),
    }
}

fn known_device(device_id: &str) -> Result<(), Response> {
    if device_id == LOCAL_DEVICE_ID {
        Ok(())
    } else {
        Err(Response::error("unknown_device"))
    }
}

/// The wire mirror deliberately excludes free text and frame bytes. This is a local-only protocol.
pub fn handle(req: Request, core: &Controller) -> Response {
    match req {
        Request::ListDevices => {
            let status = core.status();
            Response::data(json!({"devices":[{
                "id":LOCAL_DEVICE_ID,
                "online":status.online,
                "backend":status.backend,
                "capabilities":status.capabilities,
                "session_id":status.session_id
            }]}))
        }
        Request::AcquireLease {
            device_id,
            ttl_ms,
            actor_id,
        } => {
            if let Err(error) = known_device(&device_id) {
                return error;
            }
            if actor_id.trim().is_empty() || ttl_ms == 0 || ttl_ms > MAX_LEASE_TTL_MS {
                return Response::error("invalid_action");
            }
            match core.acquire_ai(Duration::from_millis(ttl_ms), &actor_id) {
                Ok(lease) => Response::data(json!({
                    "lease_id":lease.id,
                    "fence":lease.fence,
                    "session_id":lease.session_id,
                    "actor_id":lease.actor_id,
                    "ttl_ms":ttl_ms
                })),
                Err(error) => error_for(error),
            }
        }
        Request::ReleaseLease {
            device_id,
            lease_id,
            fence,
            session_id,
        } => {
            if let Err(error) = known_device(&device_id) {
                return error;
            }
            match core.release_ai(&lease(lease_id, fence, session_id)) {
                Ok(()) => Response::data(core.status_json()),
                Err(error) => error_for(error),
            }
        }
        Request::TakeOver { device_id } => {
            if let Err(error) = known_device(&device_id) {
                return error;
            }
            core.take_over();
            Response::data(core.status_json())
        }
        Request::ReleaseHuman { device_id } => {
            if let Err(error) = known_device(&device_id) {
                return error;
            }
            core.release_human();
            Response::data(core.status_json())
        }
        Request::Pause { device_id } => {
            if let Err(error) = known_device(&device_id) {
                return error;
            }
            core.pause();
            Response::data(core.status_json())
        }
        Request::Resume { device_id } => {
            if let Err(error) = known_device(&device_id) {
                return error;
            }
            core.resume();
            Response::data(core.status_json())
        }
        Request::Reconnect { device_id } => {
            if let Err(error) = known_device(&device_id) {
                return error;
            }
            match core.reconnect() {
                Ok(()) => Response::data(core.status_json()),
                Err(error) => error_for(error),
            }
        }
        Request::HumanInput {
            device_id,
            action,
            timeout_ms,
        } => {
            if let Err(error) = known_device(&device_id) {
                return error;
            }
            let timeout = match timeout(timeout_ms) {
                Ok(timeout) => timeout,
                Err(error) => return error,
            };
            let kind = redact_action(&action);
            match core.human_input(action, timeout) {
                Ok(()) => Response::data(json!({"executed":kind,"owner":"human"})),
                Err(error) => error_for(error),
            }
        }
        Request::Execute {
            device_id,
            lease_id,
            fence,
            session_id,
            action,
            timeout_ms,
        } => {
            if let Err(error) = known_device(&device_id) {
                return error;
            }
            let timeout = match timeout(timeout_ms) {
                Ok(timeout) => timeout,
                Err(error) => return error,
            };
            let kind = redact_action(&action);
            let lease = lease(lease_id, fence, session_id);
            match core.submit_correlated(&lease, action) {
                Ok(request_id) => match core.drain_correlated(request_id, timeout) {
                    Ok(DrainOutcome::Executed { lease_valid: true }) => {
                        Response::data(json!({"executed":kind,"lease_valid":true}))
                    }
                    Ok(DrainOutcome::Executed { lease_valid: false }) => Response::data(json!({
                        "executed":kind,
                        "lease_valid":false,
                        "outcome":"executed_but_lease_invalidated"
                    })),
                    Ok(DrainOutcome::NotQueued) => Response::error("action_not_queued"),
                    Err(error) => error_for(error),
                },
                Err(error) => error_for(error),
            }
        }
        Request::GetStatus { device_id } => {
            if let Err(error) = known_device(&device_id) {
                return error;
            }
            Response::data(core.status_json())
        }
        Request::GetBackend { device_id } => {
            if let Err(error) = known_device(&device_id) {
                return error;
            }
            Response::data(json!({
                "device_id":LOCAL_DEVICE_ID,
                "backend":core.backend_status(),
                "capabilities":core.capabilities()
            }))
        }
    }
}

trait StatusJson {
    fn status_json(&self) -> Value;
}

impl StatusJson for Controller {
    fn status_json(&self) -> Value {
        serde_json::to_value(self.status())
            .unwrap_or_else(|_| json!({"error":"status_serialization"}))
    }
}

pub fn redact_action(action: &Action) -> Value {
    match action {
        Action::Tap { x, y } => json!({"tap":{"x":x,"y":y}}),
        Action::Swipe { x1, y1, x2, y2 } => {
            json!({"swipe":{"x1":x1,"y1":y1,"x2":x2,"y2":y2}})
        }
        Action::InputText { .. } => json!({"input_text":"[redacted]"}),
        Action::PressKey { .. } => json!({"press_key":"[redacted]"}),
    }
}

/// General log redactor. Wire dispatch parses JSON directly and never logs raw requests.
pub fn redact_text(input: &str) -> String {
    let mut map = BTreeMap::new();
    for line in input.lines() {
        for token in line.split(|c: char| !c.is_alphanumeric()) {
            if token.len() >= 8 && token.chars().any(|c| c.is_ascii_digit()) {
                map.insert(token.to_string(), "[redacted]".to_string());
            }
        }
    }
    let mut out = input.to_string();
    for (key, value) in map {
        out = out.replace(&key, &value);
    }
    out
}

pub fn capability_names(capabilities: &[Capability]) -> Vec<&'static str> {
    capabilities
        .iter()
        .map(|capability| match capability {
            Capability::ScreenStream => "screen_stream",
            Capability::MockObservation => "mock_observation",
            Capability::Touch => "touch",
            Capability::TextInput => "text_input",
            Capability::KeyInput => "key_input",
            Capability::UiTree => "ui_tree",
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use mgo_backend_android::{MockAndroidBackend, MockFailure};
    use mgo_core::{Backend, BackendStatus, Owner};
    use std::sync::{
        Arc, Barrier, Condvar, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc,
    };

    struct BlockingBackend {
        attempts: AtomicU64,
        executed: Mutex<(u64, Option<String>)>,
        started: mpsc::Sender<()>,
        gate: Arc<(Mutex<bool>, Condvar)>,
    }

    impl Backend for BlockingBackend {
        fn capabilities(&self) -> Vec<Capability> {
            vec![Capability::MockObservation, Capability::Touch]
        }

        fn status(&self) -> BackendStatus {
            let executed = self.executed.lock().unwrap();
            BackendStatus {
                name: "protocol-blocking-mock".into(),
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
    }

    fn core() -> Controller {
        Controller::new(Some(Arc::new(MockAndroidBackend::new(
            MockFailure::None,
            Duration::ZERO,
        ))))
    }

    #[test]
    fn queue_deadline_error_explicitly_reports_not_executed() {
        assert_eq!(
            error_for(ControlError::DeadlineExceeded),
            Response {
                ok: false,
                data: json!({
                    "error": {"code": "action_deadline_exceeded"},
                    "executed": false
                }),
            }
        );
    }

    #[test]
    fn text_never_persisted_or_echoed() {
        assert_eq!(redact_text("password=secret123"), "password=[redacted]");
        assert_eq!(
            redact_action(&Action::InputText {
                text: "secret".into()
            }),
            json!({"input_text":"[redacted]"})
        );
        assert_eq!(
            redact_action(&Action::PressKey {
                key: "secret".into()
            }),
            json!({"press_key":"[redacted]"})
        );
        let response = handle(
            Request::HumanInput {
                device_id: "local".into(),
                action: Action::PressKey {
                    key: "secret-key-value".into(),
                },
                timeout_ms: 100,
            },
            &core(),
        );
        let serialized = serde_json::to_string(&response).unwrap();
        assert!(response.ok);
        assert!(!serialized.contains("secret-key-value"));
        assert!(serialized.contains("[redacted]"));
    }

    #[test]
    fn action_wire_shape_and_session_contract_round_trip() {
        let action: Action =
            serde_json::from_str(r#"{"action":"tap","params":{"x":10,"y":20}}"#).unwrap();
        assert_eq!(action, Action::Tap { x: 10, y: 20 });
        let req: Request = serde_json::from_str(
            r#"{"op":"execute","device_id":"local","lease_id":1,"fence":1,"session_id":2,"action":{"action":"tap","params":{"x":10,"y":20}}}"#,
        )
        .unwrap();
        assert!(matches!(req, Request::Execute { session_id: 2, .. }));
    }

    #[test]
    fn numeric_fields_are_not_redacted_before_dispatch() {
        let core = core();
        let lease = core
            .acquire_ai(Duration::from_secs(5), "protocol-test")
            .unwrap();
        let response = handle(
            Request::Execute {
                device_id: "local".into(),
                lease_id: lease.id,
                fence: lease.fence,
                session_id: lease.session_id,
                action: Action::Tap {
                    x: 12_345_678,
                    y: 90_123_456,
                },
                timeout_ms: 100,
            },
            &core,
        );
        assert_eq!(
            response,
            Response::data(json!({
                "executed":{"tap":{"x":12_345_678,"y":90_123_456}},
                "lease_valid":true
            }))
        );
    }

    #[test]
    fn concurrent_execute_responses_match_their_requested_actions() {
        let core = Controller::new(Some(Arc::new(MockAndroidBackend::new(
            MockFailure::None,
            Duration::from_millis(25),
        ))));
        let lease = core
            .acquire_ai(Duration::from_secs(5), "protocol-test")
            .unwrap();
        let barrier = Arc::new(Barrier::new(3));
        let spawn = |action| {
            let core = core.clone();
            let barrier = barrier.clone();
            let lease = lease.clone();
            std::thread::spawn(move || {
                barrier.wait();
                handle(
                    Request::Execute {
                        device_id: "local".into(),
                        lease_id: lease.id,
                        fence: lease.fence,
                        session_id: lease.session_id,
                        action,
                        timeout_ms: 1_000,
                    },
                    &core,
                )
            })
        };
        let tap = spawn(Action::Tap { x: 1, y: 2 });
        let swipe = spawn(Action::Swipe {
            x1: 10,
            y1: 20,
            x2: 30,
            y2: 40,
        });
        barrier.wait();
        assert_eq!(
            tap.join().unwrap(),
            Response::data(json!({
                "executed":{"tap":{"x":1,"y":2}},
                "lease_valid":true
            }))
        );
        assert_eq!(
            swipe.join().unwrap(),
            Response::data(json!({
                "executed":{"swipe":{"x1":10,"y1":20,"x2":30,"y2":40}},
                "lease_valid":true
            }))
        );
        assert_eq!(core.backend_status().unwrap().action_calls, 2);
        assert_eq!(core.queued(), 0);
    }

    #[test]
    fn post_dispatch_takeover_reports_execution_without_claiming_valid_lease() {
        let (started_tx, started_rx) = mpsc::channel();
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let core = Controller::new(Some(Arc::new(BlockingBackend {
            attempts: AtomicU64::new(0),
            executed: Mutex::default(),
            started: started_tx,
            gate: gate.clone(),
        })));
        let lease = core
            .acquire_ai(Duration::from_secs(5), "protocol-test")
            .unwrap();
        let worker_core = core.clone();
        let worker = std::thread::spawn(move || {
            handle(
                Request::Execute {
                    device_id: "local".into(),
                    lease_id: lease.id,
                    fence: lease.fence,
                    session_id: lease.session_id,
                    action: Action::Tap { x: 1, y: 2 },
                    timeout_ms: 1_000,
                },
                &worker_core,
            )
        });
        started_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        let in_flight = handle(
            Request::GetBackend {
                device_id: "local".into(),
            },
            &core,
        );
        core.take_over();
        let (lock, cv) = &*gate;
        *lock.lock().unwrap() = true;
        cv.notify_all();
        assert_eq!(
            worker.join().unwrap(),
            Response::data(json!({
                "executed":{"tap":{"x":1,"y":2}},
                "lease_valid":false,
                "outcome":"executed_but_lease_invalidated"
            }))
        );
        assert!(in_flight.ok);
        let pending = &in_flight.data["backend"];
        assert_eq!(pending["action_attempts"], json!(1));
        assert_eq!(pending["action_calls"], json!(0));
        assert_eq!(pending["last_action"], Value::Null);
        assert_eq!(pending["input_reached_device"], json!(false));
        let completed = core.backend_status().unwrap();
        assert_eq!(completed.action_attempts, 1);
        assert_eq!(completed.action_calls, 1);
        assert_eq!(completed.last_action.as_deref(), Some("tap"));
        assert!(!completed.input_reached_device);
    }

    #[test]
    fn actor_identity_is_returned_and_mismatch_is_rejected() {
        let core = core();
        let acquired = handle(
            Request::AcquireLease {
                device_id: "local".into(),
                ttl_ms: 5_000,
                actor_id: "actor-a".into(),
            },
            &core,
        );
        assert_eq!(acquired.data["actor_id"], "actor-a");
        assert_eq!(
            core.acquire_ai(Duration::from_secs(5), "actor-a")
                .unwrap()
                .actor_id,
            "actor-a"
        );
        assert_eq!(
            handle(
                Request::AcquireLease {
                    device_id: "local".into(),
                    ttl_ms: 5_000,
                    actor_id: "actor-b".into(),
                },
                &core
            ),
            Response::error("actor_mismatch")
        );
    }

    #[test]
    fn takeover_then_late_action_has_stable_error_code() {
        let core = core();
        let lease = core
            .acquire_ai(Duration::from_secs(5), "protocol-test")
            .unwrap();
        core.take_over();
        let response = handle(
            Request::Execute {
                device_id: "local".into(),
                lease_id: lease.id,
                fence: lease.fence,
                session_id: lease.session_id,
                action: Action::Tap { x: 1, y: 2 },
                timeout_ms: 100,
            },
            &core,
        );
        assert_eq!(response, Response::error("invalid_lease"));
        let backend = core.backend_status().unwrap();
        assert_eq!(backend.action_calls, 0);
        assert_eq!(backend.action_attempts, 0);
    }

    #[test]
    fn wrong_session_is_rejected_even_when_ids_match() {
        let core = core();
        let lease = core
            .acquire_ai(Duration::from_secs(5), "protocol-test")
            .unwrap();
        let response = handle(
            Request::Execute {
                device_id: "local".into(),
                lease_id: lease.id,
                fence: lease.fence,
                session_id: lease.session_id.wrapping_add(1),
                action: Action::Tap { x: 1, y: 2 },
                timeout_ms: 100,
            },
            &core,
        );
        assert_eq!(response, Response::error("invalid_lease"));
        let backend = core.backend_status().unwrap();
        assert_eq!(backend.action_calls, 0);
        assert_eq!(backend.action_attempts, 0);
    }

    #[test]
    fn invalid_lease_ttl_is_rejected_without_state_change() {
        let core = core();
        for ttl_ms in [0, MAX_LEASE_TTL_MS + 1, u64::MAX] {
            assert_eq!(
                handle(
                    Request::AcquireLease {
                        device_id: "local".into(),
                        ttl_ms,
                        actor_id: "protocol-test".into(),
                    },
                    &core,
                ),
                Response::error("invalid_action")
            );
        }
        assert_eq!(core.status().owner, Owner::Idle);
        assert!(core.status().lease.is_none());
        assert_eq!(
            core.acquire_ai(Duration::ZERO, "protocol-test"),
            Err(ControlError::InvalidAction)
        );
        assert_eq!(
            core.acquire_ai(Duration::from_millis(u64::MAX), "protocol-test"),
            Err(ControlError::InvalidAction)
        );
    }

    #[test]
    fn exact_maximum_lease_ttl_is_accepted() {
        let core = core();
        let response = handle(
            Request::AcquireLease {
                device_id: "local".into(),
                ttl_ms: MAX_LEASE_TTL_MS,
                actor_id: "protocol-test".into(),
            },
            &core,
        );
        assert!(response.ok, "{response:?}");
        assert_eq!(response.data["ttl_ms"], MAX_LEASE_TTL_MS);
        assert_eq!(response.data["actor_id"], "protocol-test");
        assert_eq!(core.status().owner, Owner::Ai);
        assert!(core.status().lease.is_some());
    }

    #[test]
    fn unknown_device_and_invalid_timeout_are_rejected() {
        let core = core();
        assert_eq!(
            handle(
                Request::GetStatus {
                    device_id: "other".into()
                },
                &core
            ),
            Response::error("unknown_device")
        );
        let lease = core
            .acquire_ai(Duration::from_secs(5), "device-test")
            .unwrap();
        assert_eq!(
            handle(
                Request::Execute {
                    device_id: "other".into(),
                    lease_id: lease.id,
                    fence: lease.fence,
                    session_id: lease.session_id,
                    action: Action::Tap { x: 0, y: 0 },
                    timeout_ms: 100,
                },
                &core
            ),
            Response::error("unknown_device")
        );
        assert_eq!(
            handle(
                Request::ReleaseLease {
                    device_id: "other".into(),
                    lease_id: lease.id,
                    fence: lease.fence,
                    session_id: lease.session_id,
                },
                &core
            ),
            Response::error("unknown_device")
        );
        assert_eq!(core.status().owner, Owner::Ai);
        let backend = core.backend_status().unwrap();
        assert_eq!(backend.action_calls, 0);
        assert_eq!(backend.action_attempts, 0);
        assert_eq!(
            handle(
                Request::HumanInput {
                    device_id: "local".into(),
                    action: Action::Tap { x: 0, y: 0 },
                    timeout_ms: 0,
                },
                &core
            ),
            Response::error("invalid_action")
        );
        let rejected = core.backend_status().unwrap();
        assert_eq!(rejected.action_attempts, backend.action_attempts);
        assert_eq!(rejected.action_calls, backend.action_calls);
        assert_eq!(rejected.last_action, backend.last_action);
    }
}

pub mod phase1;
