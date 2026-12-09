//! Authenticated, single-claim transport for the *same* phone API DTOs and dispatcher.
//! No other listener shares this session. The stop client holds no action authority.
use super::*;
use mgo_core::phase1::domain::{AuthorityScope, ControlDirection, DeploymentMode, TargetKind};
use mgo_daemon::http::RpcBridge;
use mgo_daemon::phone_api::dto::{EvidenceKindWire, EvidenceReferenceWire};
use mgo_daemon::phone_api_server::{PHONE_TARGET_ID, PHONE_TARGET_LINEAGE_ID};
use serde_json::{Value, json};
#[cfg(test)]
use std::fs;

#[derive(Clone)]
struct BridgeBinding {
    token: String,
    device_id: DeviceId,
    session_id: SessionId,
    claim_id: ClaimId,
    claim_epoch: ClaimEpoch,
    fence_epoch: FenceEpoch,
    grant_id: Option<GrantId>,
    operation_id: OperationId,
    idempotency_key: IdempotencyKey,
}

/// The only HTTP bridge for the authenticated USB lane. It owns no authority:
/// the binding is a short-lived capability projection, and every frame request
/// is delegated to the existing private route and the same SessionRuntime.
struct BrowserBridge {
    adapter: Arc<Adapter>,
    runtime: Arc<SessionRuntime<PhoneLedger, PhoneAudit, PhoneJournal>>,
    broker: Arc<TakeoverBroker>,
    clock: Arc<PhoneApiClock>,
    binding: Mutex<Option<BridgeBinding>>,
}

impl BrowserBridge {
    fn response(status: u16, value: Value) -> Option<(u16, Vec<u8>)> {
        Some((status, serde_json::to_vec(&value).ok()?))
    }

    fn error(status: u16, code: ErrorCode) -> Option<(u16, Vec<u8>)> {
        Self::response(
            status,
            json!({"ok": false, "data": {"error": {"code": code.as_str()}}}),
        )
    }

    fn data(value: Value) -> Option<(u16, Vec<u8>)> {
        Self::response(200, json!({"ok": true, "data": value}))
    }

    fn closed(value: &Value, allowed: &[&str]) -> Result<(), ErrorCode> {
        let object = value.as_object().ok_or(ErrorCode::InvalidRequest)?;
        if object.keys().any(|key| !allowed.contains(&key.as_str())) {
            return Err(ErrorCode::InvalidRequest);
        }
        Ok(())
    }

    fn value_string<'a>(value: &'a Value, key: &str) -> Result<&'a str, ErrorCode> {
        value
            .get(key)
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .ok_or(ErrorCode::InvalidRequest)
    }

    fn value_u64(value: &Value, key: &str) -> Result<u64, ErrorCode> {
        value
            .get(key)
            .and_then(Value::as_u64)
            .ok_or(ErrorCode::InvalidRequest)
    }

    fn open(&self, value: &Value) -> Result<Value, ErrorCode> {
        Self::closed(value, &["op", "request"])?;
        let request = value.get("request").ok_or(ErrorCode::InvalidRequest)?;
        Self::closed(request, &["device_id", "session_id"])?;
        let session = self.runtime.session().ok_or(ErrorCode::StaleSession)?;
        if Self::value_string(request, "device_id")? != session.device_id.as_str()
            || Self::value_string(request, "session_id")? != session.session_id.as_str()
        {
            return Err(ErrorCode::StaleSession);
        }
        let token = format!("bridge-{}", operation().map_err(|_| DENY)?);
        let operation_id = operation().map_err(|_| DENY)?;
        let idempotency_key =
            IdempotencyKey::new(format!("frame-input-{}", operation_id.as_str()))?;
        let grant_id = self.adapter.active_grant.lock().map_err(|_| DENY)?.clone();
        let binding = BridgeBinding {
            token: token.clone(),
            device_id: session.device_id.clone(),
            session_id: session.session_id.clone(),
            claim_id: session.claim_id.clone(),
            claim_epoch: session.claim_epoch,
            fence_epoch: session.fence_epoch,
            grant_id: grant_id.clone(),
            operation_id: operation_id.clone(),
            idempotency_key: idempotency_key.clone(),
        };
        *self.binding.lock().map_err(|_| DENY)? = Some(binding);
        Ok(json!({
            "phone_bridge": {
                "bridge_token": token,
                "device_id": session.device_id,
                "session_id": session.session_id,
                "claim_id": session.claim_id,
                "claim_epoch": session.claim_epoch.get(),
                "fence_epoch": session.fence_epoch.get(),
                "grant_id": grant_id.map(|id| id.to_string()),
                "operation_id": operation_id,
                "idempotency_key": idempotency_key,
                "stream_id": format!("usb-stream-{}", session.session_generation.get()),
                "subscription_id": format!("usb-sub-{}", session.session_generation.get()),
            }
        }))
    }

    fn checked_route(&self, value: &Value) -> Result<Value, ErrorCode> {
        Self::closed(value, &["op", "bridge_token", "binding", "request"])?;
        let supplied = value.get("binding").ok_or(ErrorCode::InvalidRequest)?;
        Self::closed(
            supplied,
            &[
                "device_id",
                "session_id",
                "claim_id",
                "claim_epoch",
                "fence_epoch",
                "grant_id",
                "operation_id",
                "idempotency_key",
                "stream_id",
                "subscription_id",
            ],
        )?;
        let binding = self
            .binding
            .lock()
            .map_err(|_| DENY)?
            .clone()
            .ok_or(ErrorCode::StaleSession)?;
        if Self::value_string(value, "bridge_token")? != binding.token {
            return Err(ErrorCode::PermissionDenied);
        }
        let supplied = value.get("binding").ok_or(ErrorCode::InvalidRequest)?;
        if Self::value_string(supplied, "device_id")? != binding.device_id.as_str()
            || Self::value_string(supplied, "session_id")? != binding.session_id.as_str()
            || Self::value_string(supplied, "claim_id")? != binding.claim_id.as_str()
            || Self::value_u64(supplied, "claim_epoch")? != binding.claim_epoch.get()
            || Self::value_u64(supplied, "fence_epoch")? != binding.fence_epoch.get()
        {
            return Err(ErrorCode::StaleFence);
        }
        let session = self.runtime.session().ok_or(ErrorCode::StaleSession)?;
        if session.device_id != binding.device_id
            || session.session_id != binding.session_id
            || session.claim_id != binding.claim_id
            || session.claim_epoch != binding.claim_epoch
            || session.fence_epoch != binding.fence_epoch
        {
            return Err(ErrorCode::StaleSession);
        }
        let current_grant = self.adapter.active_grant.lock().map_err(|_| DENY)?.clone();
        if current_grant != binding.grant_id {
            return Err(ErrorCode::HumanActionNotAuthorized);
        }
        let mut route = json!({
            "op": value.get("op").ok_or(ErrorCode::InvalidRequest)?,
            "request": value.get("request").ok_or(ErrorCode::InvalidRequest)?,
        });
        let request = route
            .get_mut("request")
            .and_then(Value::as_object_mut)
            .ok_or(ErrorCode::InvalidRequest)?;
        if value.get("op").and_then(Value::as_str) == Some("frame_input")
            && (Self::value_string(
                value.get("request").ok_or(ErrorCode::InvalidRequest)?,
                "operation_id",
            )? != binding.operation_id.as_str()
                || Self::value_string(
                    value.get("request").ok_or(ErrorCode::InvalidRequest)?,
                    "idempotency_key",
                )? != binding.idempotency_key.as_str())
        {
            return Err(ErrorCode::PermissionDenied);
        }
        // The server-bound envelope is deliberately not forwarded as a new
        // authority assertion. The existing route rechecks its own key/gate.
        for key in ["claim_id", "claim_epoch", "fence_epoch", "grant_id"] {
            request.remove(key);
        }
        Ok(route)
    }

    fn human_takeover(&self, value: &Value) -> Result<Value, ErrorCode> {
        Self::closed(value, &["op", "request"])?;
        let request = value.get("request").ok_or(ErrorCode::InvalidRequest)?;
        Self::closed(request, &["device_id", "session_id"])?;
        self.adapter.caller.verify()?;
        let session = self.runtime.session().ok_or(ErrorCode::StaleSession)?;
        if Self::value_string(request, "device_id")? != session.device_id.as_str()
            || Self::value_string(request, "session_id")? != session.session_id.as_str()
        {
            return Err(ErrorCode::StaleSession);
        }
        let ctx = self.clock.context();
        let id = operation()?;
        let credential = HumanTakeoverCredential {
            credential_id: CredentialId::new(id.as_str())?,
            issuer: "local-os-presence".into(),
            subject_actor_id: ActorId::new("local-os-approver")?,
            nonce: Nonce::new(id.as_str())?,
            device_id: session.device_id.clone(),
            session_id: session.session_id.clone(),
            claim_id: session.claim_id.clone(),
            claim_epoch: session.claim_epoch,
            os_user_id: self.adapter.caller.uid(),
            os_session_id: self.adapter.caller.sid(),
            issued_at: ctx.at,
            expires_at: TimestampMs(ctx.at.0.saturating_add(12_000)),
            scope: HumanActionScope::new(vec![
                HumanActionKind::Tap,
                HumanActionKind::Swipe,
                HumanActionKind::Release,
            ])?,
            proof: CredentialProof::OsAttestation {
                method: "local-authentication".into(),
                attestation: mgo_core::phase1::action::SensitiveText::new(id.as_str()),
            },
        };
        self.broker.arm(credential.clone())?;
        let decision = self.runtime.human_takeover(
            HumanTakeoverRequest {
                actor: ActorIdentity::ai_or_untrusted_same_user(ActorId::new(format!(
                    "mirror-{}",
                    self.adapter.caller.pid,
                ))?),
                credential,
                requested_at: ctx.at,
            },
            ctx.now,
        );
        match decision {
            HumanTakeoverDecision::Accepted { transition } => {
                let grant_id = transition.grant.grant_id.clone();
                *self.adapter.active_grant.lock().map_err(|_| DENY)? = Some(grant_id.clone());
                Ok(json!({
                    "takeover": "accepted",
                    "grant_id": grant_id,
                    "fence_epoch": transition.fence_epoch.get(),
                    "scope": ["tap", "swipe", "release"],
                }))
            }
            HumanTakeoverDecision::Rejected { error, .. } => Err(error),
        }
    }

    fn frame(&self, value: &Value) -> Result<Value, ErrorCode> {
        let route = self.checked_route(value)?;
        let line = serde_json::to_vec(&route).map_err(|_| ErrorCode::InvalidRequest)?;
        phone_private::route_browser(&line, &self.adapter, &self.runtime, &self.clock)?
            .ok_or(ErrorCode::InvalidRequest)
    }
}

impl RpcBridge for BrowserBridge {
    fn handle_rpc(&self, body: &[u8]) -> Option<(u16, Vec<u8>)> {
        let value: Value = match serde_json::from_slice(body) {
            Ok(value) => value,
            Err(_) => return Self::error(400, ErrorCode::InvalidRequest),
        };
        let op = value.get("op").and_then(Value::as_str).unwrap_or("");
        let result = match op {
            "bridge_open" => self.open(&value),
            "human_takeover" => self.human_takeover(&value),
            "frame_next" | "frame_input" => self.frame(&value),
            // The browser's read-only metadata queries are served from this
            // same runtime. No legacy controller mutation is reachable.
            "list_devices" => Ok(json!({"devices": [self.device_status()]})),
            "get_status" => {
                let device = value.get("device_id").and_then(Value::as_str);
                if device == Some(self.device().as_str()) {
                    Ok(self.status())
                } else {
                    Err(ErrorCode::UnknownDevice)
                }
            }
            "get_backend" => {
                let device = value.get("device_id").and_then(Value::as_str);
                if device == Some(self.device().as_str()) {
                    Ok(self.backend())
                } else {
                    Err(ErrorCode::UnknownDevice)
                }
            }
            _ => Err(ErrorCode::UnsupportedCapability),
        };
        match result {
            Ok(value) => Self::data(value),
            Err(error) => Self::error(200, error),
        }
    }
}

impl BrowserBridge {
    fn device(&self) -> DeviceId {
        self.runtime
            .session()
            .map(|session| session.device_id)
            .unwrap_or_else(|| self.adapter.device.clone())
    }

    fn device_status(&self) -> Value {
        let session = self.runtime.session();
        json!({
            "id": self.device(),
            "online": session.is_some(),
            "backend": self.backend(),
            "capabilities": ["screen_stream", "touch"],
            "session_id": session.map(|session| session.session_id),
        })
    }

    fn backend(&self) -> Value {
        json!({
            "name": "android-adb",
            "transport": "usb-adb",
            "mock": false,
            "online": self.runtime.session().is_some(),
            "real_device": true,
            "bridge": true,
            "action_calls": 0,
            "action_attempts": 0,
            "input_reached_device": false,
            "real_transport_calls": 0,
            "last_action": null,
        })
    }

    fn status(&self) -> Value {
        let session = self.runtime.session();
        let grant_id = self
            .adapter
            .active_grant
            .lock()
            .ok()
            .and_then(|grant| grant.clone())
            .map(|grant| grant.to_string());
        json!({
            "owner": "idle",
            "paused": false,
            "online": session.is_some(),
            "grant_id": grant_id,
            "queued": self.runtime.queued_actions(),
            "lease": null,
            "session_id": session.map(|session| session.session_id),
            "capabilities": ["screen_stream", "touch"],
            "backend": self.backend(),
        })
    }
}

/// One-shot AI launch authorization window, measured from service start. It
/// bounds SubmitAi, consent and USB preparation only, never service lifetime.
fn launch_window() -> Duration {
    #[cfg(test)]
    if tests::case("short-window") {
        return Duration::from_millis(300);
    }
    Duration::from_secs(12)
}

/// Claim lease renewal interval. The lease itself declares a 5 s heartbeat,
/// so the service renews at the same cadence.
fn renewal_interval() -> Duration {
    Duration::from_secs(5)
}

pub(super) fn serve(
    serial: &str,
    transport: u64,
    adb_path: Option<&str>,
    adb_sha256: Option<&str>,
    adb_version: Option<&str>,
    http_addr: Option<&str>,
) -> Result<(), ErrorCode> {
    #[cfg(test)]
    let _ = (adb_path, adb_sha256, adb_version);
    let fd = unsafe { dup(0) };
    if fd < 0 {
        return Err(DENY);
    }
    let mut socket = unsafe { UnixStream::from_raw_fd(fd) };
    let caller = Arc::new(Caller {
        stream: socket.try_clone().map_err(|_| DENY)?,
        uid: unsafe { geteuid() },
        sid: unsafe { getsid(0) },
        pid: unsafe { getppid() },
    });
    caller.verify()?;
    let _lock = host_lock()?;
    let clock = Arc::new(PhoneApiClock::new());
    let until = Instant::now() + launch_window();
    let boot = operation()?;
    let device = DeviceId::new("usb-phone-1")?;
    let actor = ActorId::new(format!("local-ai-{}", caller.pid))?;
    let scope = AuthorityScope {
        target_lineage_id: TargetLineageId::new(PHONE_TARGET_LINEAGE_ID)?,
        target_id: TargetId::new(PHONE_TARGET_ID)?,
        target_kind: TargetKind::ConnectedPhone,
        deployment_mode: DeploymentMode::DesktopInstallation,
        control_direction: ControlDirection::ConnectedPhone,
        device_id: Some(device.clone()),
        app_id: None,
        surface_id: None,
        origin_peer_id: None,
        pairing_id: None,
        remote_principal_id: None,
        remote_session_generation: None,
    };
    let adapter = Arc::new(Adapter {
        operation: Mutex::new(()),
        pending: Mutex::new(None),
        human_source: Mutex::new(None),
        frame_provider: Mutex::new(None),
        adb_path: Mutex::new(None),
        serial: serial.to_string(),
        transport_id: transport,
        active_grant: Mutex::new(None),
        frame_authorization: Mutex::new(None),
        device: device.clone(),
        binding: Mutex::new(None),
        caller: caller.clone(),
    });
    let broker = Arc::new(TakeoverBroker {
        challenge: Mutex::new(None),
        #[cfg(test)]
        policy: Some(!tests::case("stop-denied")),
    });
    let audit = Arc::new(AuditService::new(
        Arc::new(PhoneAudit::new()),
        Arc::new(PhoneJournal::new()),
    ));
    let runtime = Arc::new(
        SessionRuntime::new(
            RuntimeConfig {
                authority_scope: scope,
                daemon_boot_id: BootId::new(boot.as_str())?,
                backend_instance_id: BackendInstanceId::new(boot.as_str())?,
                protocol_version: ProtocolVersion::CURRENT,
            },
            Arc::new(HostClaimAuthority::new(
                Arc::new(PhoneLedger::new()),
                caller.clone(),
                ClaimAuthorityConfig::default(),
            )),
            audit.clone(),
            adapter.clone(),
            broker.clone(),
            Arc::new(NoPeer),
        )
        .map_err(|e| e.code)?,
    );
    // The presence gate blocks for up to eight seconds. A lease renewed
    // during that window slides its own `issued_at` forward, so the takeover
    // path validates the lease against the clock as it is *after* the gate.
    // Without this the owner's legitimate takeover is refused with
    // `stale_claim` after their fingerprint was already accepted.
    let post_gate_clock = clock.clone();
    runtime.set_post_gate_clock(Arc::new(move || post_gate_clock.context().now));
    let dispatcher = PhoneApiDispatcher::new(runtime.clone());
    #[cfg(test)]
    let adb = tests::fixture_adb()?;
    #[cfg(not(test))]
    let adb = trusted_adb(adb_path, adb_sha256, adb_version)?;
    *adapter.adb_path.lock().map_err(|_| DENY)? = Some(adb.clone());
    if let Some(http_addr) = http_addr {
        let listener = std::net::TcpListener::bind(http_addr).map_err(|_| DENY)?;
        let bridge = Arc::new(BrowserBridge {
            adapter: adapter.clone(),
            runtime: runtime.clone(),
            broker: broker.clone(),
            clock: clock.clone(),
            binding: Mutex::new(None),
        });
        let core = Controller::new(None);
        std::thread::spawn(move || {
            mgo_daemon::http::serve_with_bridge(listener, core, Some(bridge));
        });
    }
    let mut pending: Option<(guard::HumanGuard, ActionEnvelope)> = None;
    let mut input = Vec::new();
    socket.set_nonblocking(true).map_err(|_| DENY)?;
    let stop = |guard: &guard::HumanGuard, e: &ActionEnvelope| -> Result<(), ErrorCode> {
        let ctx = clock.context();
        let id = operation()?;
        let credential = HumanTakeoverCredential {
            credential_id: CredentialId::new(id.as_str())?,
            issuer: "local-os-presence".into(),
            subject_actor_id: ActorId::new("local-os-approver")?,
            nonce: Nonce::new(id.as_str())?,
            device_id: e.device_id.clone(),
            session_id: e.session_id.clone(),
            claim_id: e.claim_id.clone(),
            claim_epoch: e.claim_epoch,
            os_user_id: caller.uid(),
            os_session_id: caller.sid(),
            issued_at: ctx.at,
            expires_at: TimestampMs(ctx.at.0.saturating_add(12_000)),
            scope: HumanActionScope::new(vec![HumanActionKind::Release])?,
            proof: CredentialProof::OsAttestation {
                method: "local-authentication".into(),
                attestation: mgo_core::phase1::action::SensitiveText::new(id.as_str()),
            },
        };
        // A fresh presence window starts at request time, independent of service lifetime.
        broker.arm(credential.clone())?;
        let decision = runtime.human_takeover(
            HumanTakeoverRequest {
                actor: ActorIdentity::ai_or_untrusted_same_user(ActorId::new(format!(
                    "stop-{}",
                    guard.pid()
                ))?),
                credential,
                requested_at: ctx.at,
            },
            ctx.now,
        );
        if let HumanTakeoverDecision::Accepted { transition } = decision {
            *adapter.active_grant.lock().map_err(|_| DENY)? =
                Some(transition.grant.grant_id.clone());
            if transition.previous_fence_epoch != e.fence_epoch || runtime.queued_actions() != 0 {
                return Err(ErrorCode::OwnershipUncertain);
            }
            #[cfg(test)]
            fs::write(
                tests::fixture_dir().join("removed"),
                transition.queued_ai_removed.to_string(),
            )
            .unwrap();
            guard.notify(b'F');
            Ok(())
        } else {
            Err(DENY)
        }
    };
    let result = (|| {
        let mut last_renewal = Instant::now();
        loop {
            // The claim lease declares a heartbeat interval; the service renews
            // the same lease while it runs so a long-lived session keeps its
            // ownership. A refused renewal leaves the lease untouched and the
            // existing stale/uncertain error semantics apply.
            if last_renewal.elapsed() >= renewal_interval() {
                last_renewal = Instant::now();
                if let Some(session) = runtime.session() {
                    let ctx = clock.context();
                    let _ = runtime.renew_claim_lease(&session.device_id, ctx.now);
                }
            }
            // The one-shot AI launch window ends at `until`; the service does not. A launch
            // still pending then is fenced exactly as the former process exit fenced it.
            if Instant::now() >= until
                && let Some((_, e)) = pending.take()
            {
                adapter.pending.lock().map_err(|_| DENY)?.take();
                let ctx = clock.context();
                let _ = runtime.emergency_fence(
                    EmergencyFenceRequest {
                        actor: e.actor,
                        device_id: e.device_id,
                        session_id: e.session_id,
                        claim_id: e.claim_id,
                        claim_epoch: e.claim_epoch,
                        requested_at: ctx.at,
                    },
                    ctx.now,
                );
            }
            if let Some((guard, e)) = &pending
                && guard.stop_requested()?
            {
                stop(guard, e)?;
                pending = None;
                adapter.pending.lock().map_err(|_| DENY)?.take();
            }
            // Never block the independent stop on a partial request line. Never read ahead
            // into the next request: unexpected pipelining vetoes the final start check.
            let mut byte = [0];
            match socket.read(&mut byte) {
                Ok(0) => return Ok(()),
                Ok(1) => {}
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(3));
                    continue;
                }
                _ => return Err(DENY),
            }
            if byte[0] != b'\n' {
                if input.len() >= MAX_PHONE_API_REQUEST_BYTES {
                    return Err(ErrorCode::InvalidRequest);
                }
                input.push(byte[0]);
                continue;
            }
            let line = std::mem::take(&mut input);
            let mut version = "2";
            let reply = (|| {
                if let Some(private) = phone_private::route(&line, &adapter, &runtime, &clock)? {
                    return Ok(private);
                }
                let mut req: PhoneApiRequest =
                    serde_json::from_slice(&line).map_err(|_| ErrorCode::InvalidRequest)?;
                version = if req.api_version() == "1" { "1" } else { "2" };
                req.validate_version().map_err(|e| e.code())?;
                caller.verify()?;
                let mut prepared = None;
                match &mut req {
                    PhoneApiRequest::ClaimOpen { request: r, .. } => {
                        if r.device_id != device.as_str()
                            || r.transport_generation != transport
                            || r.actor_id != actor.as_str()
                            || r.os_user_id != caller.uid().as_str()
                            || r.os_session_id != caller.sid().as_str()
                        {
                            return Err(DENY);
                        }
                        r.daemon_instance_id = boot.to_string();
                        r.backend_exclusivity = EvidenceReferenceWire {
                            evidence_id: boot.to_string(),
                            kind: EvidenceKindWire::HostIntegration,
                            source: "local-kernel-lock".into(),
                            source_version: "1".into(),
                            observed_at_ms: clock.context().at.0,
                            hash: mgo_daemon::host_runtime::claim::sha256(boot.as_str().as_bytes())
                                .iter()
                                .map(|b| format!("{b:02x}"))
                                .collect(),
                            interpretation: "exclusive participating daemon only".into(),
                        };
                    }
                    PhoneApiRequest::SubmitAi { request: r, .. } => {
                        // AI launch authority stays one-shot and bounded by `until`.
                        if Instant::now() >= until {
                            return Err(ErrorCode::DeadlineExceeded);
                        }
                        let ctx = clock.context();
                        let e = r
                            .as_ref()
                            .clone()
                            .into_envelope(ctx.now, ctx.at)
                            .map_err(|e| e.code())?;
                        let ActionPayload::LaunchApp {
                            target: LaunchTarget::ConnectedPhone { device_id, package },
                        } = &e.action
                        else {
                            return Err(ErrorCode::UnsupportedCapability);
                        };
                        let session = runtime.session().ok_or(ErrorCode::StaleSession)?;
                        mgo_core::phase1::action::validate_action_envelope(&e, &session, ctx.now)
                            .map_err(ErrorCode::from)?;
                        if e.authority_scope != *runtime.authority_scope()
                            || device_id != &device
                            || e.actor.actor_id != actor
                            || !e.preconditions.is_empty()
                            || !e.postconditions.is_empty()
                            || e.wait_predicate.is_some()
                            || !e.held_inputs.is_empty()
                            || e.cancellation_token.is_some()
                        {
                            return Err(DENY);
                        }
                        if let Some((_, existing)) = &pending {
                            if *existing != e {
                                return Err(DENY);
                            }
                        } else {
                            // A human who has already taken over excludes AI
                            // work. Refuse it here, before the consent gate,
                            // so the owner is not asked for a second
                            // fingerprint to approve a launch the runtime is
                            // going to refuse anyway. `submit_ai` still makes
                            // the same check at admission.
                            if runtime.ai_excluded_by_human_grant(ctx.at) {
                                return Err(ErrorCode::HumanActionNotAuthorized);
                            }
                            let deadline = until.min(
                                Instant::now()
                                    + Duration::from_millis(
                                        e.deadline.millis.0.saturating_sub(clock.context().now.0),
                                    ),
                            );
                            let usb = UsbLaunch::prepare(
                                adb.clone(),
                                serial.into(),
                                transport,
                                package.clone(),
                                deadline,
                            )
                            .map_err(|_| ErrorCode::UnknownDevice)?;
                            let guard = guard::HumanGuard::open(&e, deadline)?;
                            let consent = Consent::obtain(
                                &e,
                                &caller,
                                serial,
                                transport,
                                deadline,
                                #[cfg(test)]
                                tests::presence_policy(),
                            );
                            let (actor_id, actor_class, outcome) = match &consent {
                                Ok(_) => (
                                    ActorId::new("local-os-approver")?,
                                    ActorClass::HumanBrokerVerified,
                                    HumanCredentialAuditOutcome::Accepted,
                                ),
                                Err(err) => (
                                    e.actor.actor_id.clone(),
                                    e.actor.actor_class,
                                    match err {
                                        ErrorCode::BrokerUnavailable => {
                                            HumanCredentialAuditOutcome::BrokerUnavailable
                                        }
                                        ErrorCode::DeadlineExceeded => {
                                            HumanCredentialAuditOutcome::Expired
                                        }
                                        _ => HumanCredentialAuditOutcome::Invalid,
                                    },
                                ),
                            };
                            audit.record(
                                AuditContext {
                                    actor: AuditActor {
                                        actor_id: Some(actor_id),
                                        actor_class,
                                    },
                                    device_id: Some(device.clone()),
                                    session_id: Some(e.session_id.clone()),
                                    claim_id: Some(e.claim_id.clone()),
                                    claim_epoch: Some(e.claim_epoch),
                                    fence_epoch: Some(e.fence_epoch),
                                    operation_id: Some(e.operation_id.clone()),
                                },
                                AuditEvent::HumanCredential {
                                    credential_id: CredentialId::new(operation()?.as_str())?,
                                    outcome,
                                },
                                clock.context().at,
                            )?;
                            let consent = consent?;
                            if guard.stop_requested()? {
                                return Err(DENY);
                            }
                            let monitor = guard.dispatch_monitor()?;
                            prepared = Some((
                                guard,
                                e,
                                Pending {
                                    usb,
                                    consent,
                                    monitor,
                                },
                            ));
                        }
                    }
                    PhoneApiRequest::DispatchNext { .. } => {
                        if pending.is_some() && version != "2" {
                            return Err(ErrorCode::ProtocolVersionMismatch);
                        }
                    }
                    PhoneApiRequest::EmergencyFence { .. } => {}
                    _ => return Err(ErrorCode::UnsupportedCapability),
                }
                let response = dispatcher
                    .dispatch(req, clock.context())
                    .map_err(|e| e.code());
                if let Ok(response) = &response
                    && let PhoneApiOutcome::HumanTakeover {
                        decision: HumanTakeoverDecision::Accepted { transition },
                    } = &response.outcome
                {
                    *adapter.active_grant.lock().map_err(|_| DENY)? =
                        Some(transition.grant.grant_id.clone());
                }
                if let Some((g, e, p)) = prepared
                    && matches!(&response, Ok(r) if matches!(r.outcome,PhoneApiOutcome::AiAdmission{admission:PhoneApiAdmission::Admitted{..}}))
                {
                    *adapter.pending.lock().map_err(|_| DENY)? = Some(p);
                    #[cfg(test)]
                    g.notify(b'Q');
                    pending = Some((g, e));
                }
                if runtime.queued_actions() == 0
                    && let Some((g, e)) = pending.take()
                {
                    // A late stop must not replace a dispatch result, including an unknown one.
                    if g.stop_requested() == Ok(true) {
                        let _ = stop(&g, &e);
                    }
                    adapter.pending.lock().map_err(|_| DENY)?.take();
                }
                let response = response?;
                serde_json::to_value(response).map_err(|_| ErrorCode::InternalError)
            })();
            let value = match reply {
                Ok(r) => r,
                Err(e) => json!({"api_version":version,"error":{"code":e.as_str()}}),
            };
            writeln!(socket, "{value}").map_err(|_| DENY)?;
        }
    })();
    if let Some((_, e)) = pending {
        let ctx = clock.context();
        let _ = runtime.emergency_fence(
            EmergencyFenceRequest {
                actor: e.actor,
                device_id: e.device_id,
                session_id: e.session_id,
                claim_id: e.claim_id,
                claim_epoch: e.claim_epoch,
                requested_at: ctx.at,
            },
            ctx.now,
        );
    }
    result
}
