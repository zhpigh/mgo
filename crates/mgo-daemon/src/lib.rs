use axum::body::Bytes;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use base64::Engine as _;
use futures_util::{SinkExt, StreamExt};
use mgo_backends::{build_live_backends, build_mock_backends_with_count};
use mgo_core::{
    Action, ActionOutcome, ApprovalToken, AuditJournal, AuditReport, CompositeBackend,
    ConnectionState, ControlBackend, DeviceDescriptor, EffectEvidence, EffectVerdict,
    EffectVerifyConfig, ErrorCode, HighRiskPolicy, HumanInputEvent, MgoNodeInfo, ObserveSnapshot,
    PeerChallenge, PeerPublicView, PeerRegistry, PendingApproval, Platform, SessionManager,
    SessionView, encode_rgba_to_png, now_ms, verify_frame_effect,
};
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tracing::{info, warn};
use uuid::Uuid;

const MIRROR_UI_HTML: &str = include_str!("../../../apps/mirror-ui/index.html");

#[derive(Debug, Clone)]
pub struct DaemonConfig {
    pub bind_addr: SocketAddr,
    pub mock: bool,
    pub mock_devices: usize,
    pub node_id: Option<String>,
    pub node_name: String,
    pub audit_path: Option<PathBuf>,
}

impl Default for DaemonConfig {
    fn default() -> Self {
        Self {
            bind_addr: SocketAddr::from(([127, 0, 0, 1], 17320)),
            mock: false,
            mock_devices: 2,
            node_id: None,
            node_name: "mgo-local".into(),
            audit_path: None,
        }
    }
}

#[derive(Clone)]
pub struct AppState {
    pub node_info: MgoNodeInfo,
    pub backend: Arc<CompositeBackend>,
    pub sessions: Arc<SessionManager>,
    pub policy: Arc<HighRiskPolicy>,
    pub audit: Arc<AuditJournal>,
    pub peers: Arc<PeerRegistry>,
    pub verify_cfg: EffectVerifyConfig,
}

impl AppState {
    pub fn from_config(cfg: &DaemonConfig) -> Self {
        let node_id = cfg
            .node_id
            .clone()
            .unwrap_or_else(|| format!("node-{}", &Uuid::new_v4().simple().to_string()[..8]));
        let peers = Arc::new(PeerRegistry::new());
        let backend = Arc::new(if cfg.mock {
            build_mock_backends_with_count(&node_id, Arc::clone(&peers), cfg.mock_devices)
        } else {
            build_live_backends(&node_id, Arc::clone(&peers))
        });
        let audit = Arc::new(match &cfg.audit_path {
            Some(path) => AuditJournal::open_jsonl(path),
            None => AuditJournal::in_memory(),
        });
        Self {
            node_info: MgoNodeInfo {
                node_id,
                node_name: cfg.node_name.clone(),
                platform: Platform::current_host(),
                version: env!("CARGO_PKG_VERSION").into(),
                is_mock: cfg.mock,
            },
            backend,
            sessions: Arc::new(SessionManager::new()),
            policy: Arc::new(HighRiskPolicy::default()),
            audit,
            peers,
            verify_cfg: EffectVerifyConfig::default(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn audit_simple(
        &self,
        sid: Option<Uuid>,
        dev: &str,
        actor: &str,
        ev: &str,
        fence: u64,
        summary: impl Into<String>,
        is_mock: bool,
    ) {
        self.audit.record(
            sid, dev, actor, ev, fence, None, None, None, summary, is_mock,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn audit_action(
        &self,
        sid: Option<Uuid>,
        dev: &str,
        actor: &str,
        ev: &str,
        fence: u64,
        op: Option<Uuid>,
        act: &Action,
        summary: impl Into<String>,
        is_mock: bool,
    ) {
        self.audit.record(
            sid,
            dev,
            actor,
            ev,
            fence,
            op,
            Some(act.kind_name().into()),
            Some(act.payload_sha256()),
            summary,
            is_mock,
        );
    }
}

pub struct RunningDaemon {
    pub addr: SocketAddr,
    pub state: AppState,
    shutdown_tx: Option<oneshot::Sender<()>>,
    join: tokio::task::JoinHandle<()>,
}

impl RunningDaemon {
    pub fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    pub async fn shutdown(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        let _ = self.join.await;
    }
}

pub async fn start_daemon(cfg: DaemonConfig) -> Result<RunningDaemon, String> {
    if !cfg.bind_addr.ip().is_loopback() {
        return Err(format!(
            "refusing non-loopback bind address {}; mgo-daemon is loopback-only",
            cfg.bind_addr
        ));
    }
    let state = AppState::from_config(&cfg);
    let listener = TcpListener::bind(cfg.bind_addr)
        .await
        .map_err(|e| format!("bind failed: {e}"))?;
    let addr = listener.local_addr().map_err(|e| e.to_string())?;
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let router = build_router(state.clone());
    let join = tokio::spawn(async move {
        if let Err(e) = axum::serve(listener, router)
            .with_graceful_shutdown(async {
                let _ = shutdown_rx.await;
            })
            .await
        {
            warn!(error = %e, "daemon server exited with error");
        }
    });
    info!(addr = %addr, mock = cfg.mock, node_id = %state.node_info.node_id, "mgo-daemon listening");
    Ok(RunningDaemon {
        addr,
        state,
        shutdown_tx: Some(shutdown_tx),
        join,
    })
}

pub fn build_router(state: AppState) -> Router {
    Router::new()
        .route("/", get(|| async { Html(MIRROR_UI_HTML) }))
        .route("/api/v2/health", get(health))
        .route("/api/v2/devices", get(list_devices))
        .route("/api/v2/sessions", post(create_session).get(list_sessions))
        .route(
            "/api/v2/sessions/{id}",
            get(get_session).delete(delete_session),
        )
        .route("/api/v2/sessions/{id}/human/takeover", post(human_takeover))
        .route("/api/v2/sessions/{id}/human/release", post(human_release))
        .route("/api/v2/sessions/{id}/human/input", post(human_input))
        .route("/api/v2/sessions/{id}/human/approve", post(human_approve))
        .route("/api/v2/approvals/pending", get(list_pending_approvals))
        .route(
            "/api/v2/approvals/pending/{pending_id}",
            delete(dismiss_pending_approval),
        )
        .route("/api/v2/sessions/{id}/ai/acquire", post(ai_acquire))
        .route("/api/v2/sessions/{id}/ai/action", post(ai_action))
        .route("/api/v2/sessions/{id}/observe", get(observe_session))
        .route("/api/v2/audit", get(get_audit))
        .route("/api/v2/peer/pair/init", post(peer_pair_init))
        .route("/api/v2/peer/pair/confirm", post(peer_pair_confirm))
        .route("/api/v2/peer/register", post(peer_register_confirmed))
        .route("/api/v2/peer/authorize", post(peer_authorize))
        .route("/api/v2/peer/peers", get(peer_list))
        .route("/api/v2/peer/revoke", post(peer_revoke))
        .route("/api/v2/peer/remote/devices", get(peer_remote_devices))
        .route("/api/v2/peer/remote/action", post(peer_remote_action))
        .route(
            "/api/v2/peer/remote/observe/{device_id}",
            get(peer_remote_observe),
        )
        .route("/ws/v2/sessions/{id}/mirror", get(ws_mirror))
        .with_state(state)
}

#[derive(Debug, Serialize)]
struct ApiError {
    code: ErrorCode,
    error: String,
}

fn err_resp(code: ErrorCode, msg: impl Into<String>) -> axum::response::Response {
    (
        code_to_status(code),
        Json(ApiError {
            code,
            error: msg.into(),
        }),
    )
        .into_response()
}

fn code_to_status(code: ErrorCode) -> StatusCode {
    match code {
        ErrorCode::HumanControlActive | ErrorCode::StaleFence | ErrorCode::OperationInFlight => {
            StatusCode::CONFLICT
        }
        ErrorCode::LeaseRequired
        | ErrorCode::ApprovalRequired
        | ErrorCode::DeviceUnauthorized
        | ErrorCode::PeerNotPaired
        | ErrorCode::PeerNotAuthorized
        | ErrorCode::PeerRevoked => StatusCode::FORBIDDEN,
        ErrorCode::NotFound => StatusCode::NOT_FOUND,
        ErrorCode::InvalidInput => StatusCode::BAD_REQUEST,
        ErrorCode::DeviceUnavailable => StatusCode::SERVICE_UNAVAILABLE,
        ErrorCode::Internal => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

fn outcome_tag(o: &ActionOutcome) -> String {
    match o {
        ActionOutcome::Sent {
            verified_effect, ..
        } => format!("sent:{verified_effect:?}"),
        ActionOutcome::NotSent { code, .. } => format!("not_sent:{code:?}"),
        ActionOutcome::OutcomeUnknown { .. } => "outcome_unknown:sealed".into(),
    }
}

async fn execute_and_verify(
    st: &AppState,
    device_id: &str,
    action: &Action,
    simulate_unknown: bool,
    ai_guard: Option<(Uuid, Uuid, u64)>,
) -> ActionOutcome {
    let before = st.backend.latest_rgba(device_id).await.ok();

    // Close the TOCTOU window: re-validate control right AFTER awaiting `latest_rgba`
    // and immediately BEFORE dispatching `execute_action`.
    if let Some((session_id, lease_id, expected_fence)) = ai_guard {
        if let Err(e) = st
            .sessions
            .validate_ai_control(session_id, lease_id, expected_fence)
        {
            return ActionOutcome::NotSent {
                code: e.code,
                reason: e.message,
            };
        }
    } else if let Err(e) = st.sessions.assert_not_human_controlled(device_id) {
        return ActionOutcome::NotSent {
            code: e.code,
            reason: e.message,
        };
    }

    let started_ms = now_ms();
    match st
        .backend
        .execute_action(device_id, action, simulate_unknown)
        .await
    {
        Ok(exec) if exec.unknown_outcome => ActionOutcome::OutcomeUnknown {
            reason: exec.detail,
        },
        Ok(exec) => {
            let after = st
                .backend
                .fresh_rgba_after(device_id, started_ms)
                .await
                .ok();
            let evidence = match (before.as_ref(), after.as_ref()) {
                (Some(b), Some(a)) => verify_frame_effect(b, a, started_ms, &st.verify_cfg),
                _ => EffectEvidence {
                    verdict: EffectVerdict::Skipped,
                    before_age_ms: 0,
                    changed_pixels: 0,
                    cluster_pixels: 0,
                    cluster_bbox: None,
                    ignored_top_rows: st.verify_cfg.ignore_top_rows,
                    ignored_bottom_rows: st.verify_cfg.ignore_bottom_rows,
                    reason: format!("effect verification skipped ({})", exec.detail),
                },
            };
            ActionOutcome::Sent {
                verified_effect: evidence.verdict,
                evidence,
            }
        }
        Err(err) => ActionOutcome::NotSent {
            code: err.error_code(),
            reason: err.to_string(),
        },
    }
}

async fn health(State(st): State<AppState>) -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "status": "ok",
        "node": st.node_info,
        "active_sessions": st.sessions.list_sessions().len(),
        "paired_peers": st.peers.list_peers().len(),
        "timestamp_ms": now_ms(),
    }))
}

#[derive(Debug, Serialize, Deserialize)]
pub struct DevicesResponse {
    pub node: MgoNodeInfo,
    pub devices: Vec<DeviceDescriptor>,
}

async fn list_devices(State(st): State<AppState>) -> Json<DevicesResponse> {
    Json(DevicesResponse {
        node: st.node_info.clone(),
        devices: st.backend.discover_all().await,
    })
}

#[derive(Debug, Deserialize)]
struct CreateSessionRequest {
    device_id: String,
}

async fn create_session(
    State(st): State<AppState>,
    Json(req): Json<CreateSessionRequest>,
) -> axum::response::Response {
    let Some(dev) = st.backend.get_device(&req.device_id).await else {
        return err_resp(
            ErrorCode::NotFound,
            format!("device {} not found", req.device_id),
        );
    };
    if dev.state == ConnectionState::Unauthorized {
        return err_resp(
            ErrorCode::DeviceUnauthorized,
            dev.detail.unwrap_or_else(|| "unauthorized".into()),
        );
    }
    if dev.state != ConnectionState::Ready {
        return err_resp(
            ErrorCode::DeviceUnavailable,
            dev.detail
                .unwrap_or_else(|| format!("state={:?}", dev.state)),
        );
    }
    let v = st.sessions.open_session(dev.id, dev.is_mock);
    st.audit_simple(
        Some(v.session_id),
        &v.device_id,
        "system",
        "session_open",
        v.fence_epoch,
        "opened",
        v.is_mock,
    );
    (StatusCode::CREATED, Json(v)).into_response()
}

async fn list_sessions(State(st): State<AppState>) -> Json<Vec<SessionView>> {
    Json(st.sessions.list_sessions())
}

async fn get_session(State(st): State<AppState>, Path(id): Path<Uuid>) -> axum::response::Response {
    match st.sessions.get_session(id) {
        Ok(v) => Json(v).into_response(),
        Err(e) => err_resp(e.code, e.message),
    }
}

async fn delete_session(
    State(st): State<AppState>,
    Path(id): Path<Uuid>,
) -> axum::response::Response {
    match st.sessions.close_session(id) {
        Ok(v) => {
            let _ = st.backend.stop_stream(&v.device_id).await;
            st.audit_simple(
                Some(v.session_id),
                &v.device_id,
                "system",
                "session_close",
                v.fence_epoch,
                "closed",
                v.is_mock,
            );
            Json(v).into_response()
        }
        Err(e) => err_resp(e.code, e.message),
    }
}

#[derive(Debug, Default, Deserialize)]
struct TakeoverRequest {
    #[serde(default)]
    reason: Option<String>,
}

async fn human_takeover(
    State(st): State<AppState>,
    Path(id): Path<Uuid>,
    body: Option<Json<TakeoverRequest>>,
) -> axum::response::Response {
    let reason = body
        .and_then(|b| b.0.reason)
        .unwrap_or_else(|| "manual_takeover".into());
    match st.sessions.human_takeover(id, &reason) {
        Ok(v) => {
            st.audit_simple(
                Some(v.session_id),
                &v.device_id,
                "human",
                "human_takeover",
                v.fence_epoch,
                format!("human_active:{reason}"),
                v.is_mock,
            );
            Json(v).into_response()
        }
        Err(e) => err_resp(e.code, e.message),
    }
}

async fn human_release(
    State(st): State<AppState>,
    Path(id): Path<Uuid>,
) -> axum::response::Response {
    match st.sessions.human_release(id) {
        Ok(v) => {
            st.audit_simple(
                Some(v.session_id),
                &v.device_id,
                "human",
                "human_release",
                v.fence_epoch,
                "released_to_idle",
                v.is_mock,
            );
            Json(v).into_response()
        }
        Err(e) => err_resp(e.code, e.message),
    }
}

async fn human_input(
    State(st): State<AppState>,
    Path(id): Path<Uuid>,
    Json(event): Json<HumanInputEvent>,
) -> axum::response::Response {
    let (v, was_ai) = match st.sessions.human_input_preempt(id, "rest_human_input") {
        Ok(res) => res,
        Err(e) => return err_resp(e.code, e.message),
    };
    if let Err(e) = st.backend.inject_human_input(&v.device_id, &event).await {
        return err_resp(e.error_code(), e.to_string());
    }
    let ev = if was_ai {
        "human_preempt_input"
    } else {
        "human_input"
    };
    st.audit_simple(
        Some(v.session_id),
        &v.device_id,
        "human",
        ev,
        v.fence_epoch,
        "injected",
        v.is_mock,
    );
    Json(v).into_response()
}

#[derive(Debug, Deserialize)]
struct HumanApproveRequest {
    #[serde(default)]
    action: Option<Action>,
    #[serde(default)]
    action_kind: Option<String>,
    #[serde(default)]
    payload_digest: Option<String>,
    #[serde(default)]
    app_id: Option<String>,
    #[serde(default = "default_approver")]
    approver: String,
    #[serde(default)]
    ttl_ms: Option<u64>,
    #[serde(default)]
    pending_id: Option<Uuid>,
}

fn default_approver() -> String {
    "human".into()
}

async fn human_approve(
    State(st): State<AppState>,
    Path(id): Path<Uuid>,
    Json(req): Json<HumanApproveRequest>,
) -> axum::response::Response {
    let view = match st.sessions.get_session(id) {
        Ok(v) => v,
        Err(e) => return err_resp(e.code, e.message),
    };

    let token = if let Some(pending_id) = req.pending_id {
        let pending = match st.policy.take_pending(pending_id, id) {
            Ok(p) => p,
            Err((code, msg)) => return err_resp(code, msg),
        };
        match st.policy.issue_token_for_digest(
            &view.device_id,
            pending.app_id.as_deref(),
            &pending.action_kind,
            &pending.payload_digest,
            &req.approver,
            req.ttl_ms,
        ) {
            Ok(tok) => tok,
            Err((code, msg)) => return err_resp(code, msg),
        }
    } else if let Some(action) = req.action {
        st.policy.issue_token(
            &view.device_id,
            req.app_id.as_deref(),
            &action,
            &req.approver,
            req.ttl_ms,
        )
    } else if let (Some(kind), Some(digest)) = (req.action_kind, req.payload_digest) {
        match st.policy.issue_token_for_digest(
            &view.device_id,
            req.app_id.as_deref(),
            &kind,
            &digest,
            &req.approver,
            req.ttl_ms,
        ) {
            Ok(tok) => tok,
            Err((code, msg)) => return err_resp(code, msg),
        }
    } else {
        return err_resp(
            ErrorCode::InvalidInput,
            "human/approve requires `action`, `pending_id`, or (`action_kind` + `payload_digest`)",
        );
    };

    st.audit.record(
        Some(view.session_id),
        &view.device_id,
        &token.approver,
        "human_approve",
        view.fence_epoch,
        None,
        Some(token.action_kind.clone()),
        Some(token.payload_digest.clone()),
        format!(
            "issued_ttl_ms={}",
            token.expires_at_ms.saturating_sub(token.issued_at_ms)
        ),
        view.is_mock,
    );
    Json(token).into_response()
}

#[derive(Debug, Default, Deserialize)]
struct PendingApprovalsQuery {
    session_id: Option<Uuid>,
}

async fn list_pending_approvals(
    State(st): State<AppState>,
    Query(q): Query<PendingApprovalsQuery>,
) -> Json<Vec<PendingApproval>> {
    Json(st.policy.list_pending(q.session_id))
}

async fn dismiss_pending_approval(
    State(st): State<AppState>,
    Path(pending_id): Path<Uuid>,
) -> axum::response::Response {
    if st.policy.dismiss_pending(pending_id) {
        Json(serde_json::json!({ "dismissed": true, "pending_id": pending_id })).into_response()
    } else {
        err_resp(ErrorCode::NotFound, "pending approval not found")
    }
}

#[derive(Debug, Deserialize)]
struct AcquireRequest {
    #[serde(default = "default_actor")]
    actor: String,
}
fn default_actor() -> String {
    "ai-agent".into()
}

async fn ai_acquire(
    State(st): State<AppState>,
    Path(id): Path<Uuid>,
    body: Option<Json<AcquireRequest>>,
) -> axum::response::Response {
    let actor = body.map(|b| b.0.actor).unwrap_or_else(default_actor);
    match st.sessions.ai_acquire(id, &actor) {
        Ok(v) => {
            st.audit_simple(
                Some(v.session_id),
                &v.device_id,
                &actor,
                "ai_acquire",
                v.fence_epoch,
                "lease_granted",
                v.is_mock,
            );
            Json(v).into_response()
        }
        Err(e) => err_resp(e.code, e.message),
    }
}

#[derive(Debug, Deserialize)]
struct AiActionRequest {
    lease_id: Uuid,
    expected_fence_epoch: u64,
    operation_id: Uuid,
    action: Action,
    #[serde(default)]
    app_id: Option<String>,
    #[serde(default)]
    approval_token: Option<ApprovalToken>,
    #[serde(default)]
    simulate_unknown_outcome: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct AiActionResponse {
    pub operation_id: Uuid,
    pub deduplicated: bool,
    pub fence_epoch: u64,
    pub outcome: ActionOutcome,
}

async fn ai_action(
    State(st): State<AppState>,
    Path(id): Path<Uuid>,
    Json(req): Json<AiActionRequest>,
) -> axum::response::Response {
    let view = match st
        .sessions
        .validate_ai_control(id, req.lease_id, req.expected_fence_epoch)
    {
        Ok(v) => v,
        Err(e) => {
            st.audit_action(
                Some(id),
                "session",
                "ai",
                "ai_action_rejected",
                req.expected_fence_epoch,
                Some(req.operation_id),
                &req.action,
                format!("not_sent:{:?}", e.code),
                st.node_info.is_mock,
            );
            return err_resp(e.code, e.message);
        }
    };

    match st.sessions.reserve_operation(id, req.operation_id) {
        Ok(Some(cached)) => {
            st.audit_action(
                Some(id),
                &view.device_id,
                "ai",
                "ai_action_dedup",
                view.fence_epoch,
                Some(req.operation_id),
                &req.action,
                outcome_tag(&cached),
                view.is_mock,
            );
            return Json(AiActionResponse {
                operation_id: req.operation_id,
                deduplicated: true,
                fence_epoch: view.fence_epoch,
                outcome: cached,
            })
            .into_response();
        }
        Ok(None) => {}
        Err(e) => return err_resp(e.code, e.message),
    }

    if let Err((code, reason)) = st.policy.evaluate(
        &view.device_id,
        req.app_id.as_deref(),
        &req.action,
        req.approval_token.as_ref(),
    ) {
        st.sessions.cancel_in_flight(id, req.operation_id);
        if req.approval_token.is_none() {
            st.policy
                .record_pending(id, &view.device_id, req.app_id.as_deref(), &req.action);
        }
        st.audit_action(
            Some(id),
            &view.device_id,
            "ai",
            "ai_action_blocked_high_risk",
            view.fence_epoch,
            Some(req.operation_id),
            &req.action,
            "not_sent:APPROVAL_REQUIRED",
            view.is_mock,
        );
        return (
            StatusCode::FORBIDDEN,
            Json(AiActionResponse {
                operation_id: req.operation_id,
                deduplicated: false,
                fence_epoch: view.fence_epoch,
                outcome: ActionOutcome::NotSent { code, reason },
            }),
        )
            .into_response();
    }

    let outcome = execute_and_verify(
        &st,
        &view.device_id,
        &req.action,
        req.simulate_unknown_outcome,
        Some((id, req.lease_id, req.expected_fence_epoch)),
    )
    .await;
    let final_outcome = match &outcome {
        ActionOutcome::Sent { .. } | ActionOutcome::OutcomeUnknown { .. } => st
            .sessions
            .record_operation(id, req.operation_id, outcome)
            .unwrap_or_else(|e| ActionOutcome::NotSent {
                code: e.code,
                reason: e.message,
            }),
        ActionOutcome::NotSent { .. } => {
            st.sessions.cancel_in_flight(id, req.operation_id);
            outcome
        }
    };

    st.audit_action(
        Some(id),
        &view.device_id,
        "ai",
        "ai_action",
        view.fence_epoch,
        Some(req.operation_id),
        &req.action,
        outcome_tag(&final_outcome),
        view.is_mock,
    );
    let status = match &final_outcome {
        ActionOutcome::NotSent { code, .. } => code_to_status(*code),
        _ => StatusCode::OK,
    };
    (
        status,
        Json(AiActionResponse {
            operation_id: req.operation_id,
            deduplicated: false,
            fence_epoch: view.fence_epoch,
            outcome: final_outcome,
        }),
    )
        .into_response()
}

async fn observe_session(
    State(st): State<AppState>,
    Path(id): Path<Uuid>,
) -> axum::response::Response {
    let view = match st.sessions.get_session(id) {
        Ok(v) => v,
        Err(e) => return err_resp(e.code, e.message),
    };
    match build_observe_snapshot(&st, &view.device_id, view.is_mock).await {
        Ok(snap) => {
            st.audit_simple(
                Some(id),
                &view.device_id,
                "observer",
                "observe",
                view.fence_epoch,
                format!(
                    "rgba={}x{},nodes={}",
                    snap.width,
                    snap.height,
                    snap.ui_nodes.len()
                ),
                view.is_mock,
            );
            Json(snap).into_response()
        }
        Err(e) => err_resp(e.error_code(), e.to_string()),
    }
}

async fn build_observe_snapshot(
    st: &AppState,
    device_id: &str,
    is_mock: bool,
) -> Result<ObserveSnapshot, mgo_core::BackendError> {
    let frame = st.backend.latest_rgba(device_id).await?;
    let png = encode_rgba_to_png(&frame).map_err(mgo_core::BackendError::Internal)?;
    Ok(ObserveSnapshot {
        device_id: device_id.into(),
        captured_at_ms: frame.captured_at_ms,
        width: frame.width,
        height: frame.height,
        png_base64: Some(base64::engine::general_purpose::STANDARD.encode(png)),
        ui_nodes: st.backend.ui_tree(device_id).await.unwrap_or_default(),
        is_mock,
    })
}

#[derive(Debug, Default, Deserialize)]
struct AuditQuery {
    session_id: Option<Uuid>,
    limit: Option<usize>,
}

async fn get_audit(State(st): State<AppState>, Query(q): Query<AuditQuery>) -> Json<AuditReport> {
    Json(st.audit.query(q.session_id, q.limit))
}

// ---------- Peer Pairing & Authenticated Remote Control ----------

#[derive(Debug, Deserialize)]
struct PairInitRequest {
    #[serde(default)]
    peer_id: Option<String>,
    peer_name: String,
    base_url: String,
    #[serde(default = "Platform::current_host")]
    platform: Platform,
}

async fn peer_pair_init(
    State(st): State<AppState>,
    Json(req): Json<PairInitRequest>,
) -> Json<PeerChallenge> {
    let ch = st
        .peers
        .init_pairing(req.peer_id, req.peer_name, req.base_url, req.platform);
    st.audit_simple(
        None,
        &ch.peer_id,
        "owner",
        "peer_pair_init",
        0,
        "challenge_issued",
        st.node_info.is_mock,
    );
    Json(ch)
}

#[derive(Debug, Deserialize)]
struct PairConfirmRequest {
    pairing_id: Uuid,
    code: String,
}

async fn peer_pair_confirm(
    State(st): State<AppState>,
    Json(req): Json<PairConfirmRequest>,
) -> axum::response::Response {
    match st.peers.confirm_pairing(req.pairing_id, &req.code) {
        Ok(v) => {
            st.audit_simple(
                None,
                &v.peer_id,
                "owner",
                "peer_pair_confirm",
                0,
                "paired_unauth",
                st.node_info.is_mock,
            );
            Json(v).into_response()
        }
        Err((c, m)) => err_resp(c, m),
    }
}

#[derive(Debug, Deserialize)]
struct PeerRegisterRequest {
    peer_id: String,
    peer_name: String,
    base_url: String,
    platform: Platform,
    shared_key_hex: String,
    #[serde(default)]
    authorized: bool,
}

async fn peer_register_confirmed(
    State(st): State<AppState>,
    Json(req): Json<PeerRegisterRequest>,
) -> axum::response::Response {
    match st.peers.register_confirmed_peer(
        req.peer_id,
        req.peer_name,
        req.base_url,
        req.platform,
        &req.shared_key_hex,
        req.authorized,
    ) {
        Ok(v) => {
            st.audit_simple(
                None,
                &v.peer_id,
                "owner",
                "peer_register",
                0,
                format!("state:{:?}", v.state),
                st.node_info.is_mock,
            );
            Json(v).into_response()
        }
        Err((c, m)) => err_resp(c, m),
    }
}

#[derive(Debug, Deserialize)]
struct PeerAuthorizeRequest {
    peer_id: String,
    #[serde(default)]
    scopes: Vec<String>,
}

async fn peer_authorize(
    State(st): State<AppState>,
    Json(req): Json<PeerAuthorizeRequest>,
) -> axum::response::Response {
    match st.peers.authorize_peer(&req.peer_id, req.scopes) {
        Ok(v) => {
            st.audit_simple(
                None,
                &v.peer_id,
                "owner",
                "peer_authorize",
                0,
                "authorized",
                st.node_info.is_mock,
            );
            Json(v).into_response()
        }
        Err((c, m)) => err_resp(c, m),
    }
}

async fn peer_list(State(st): State<AppState>) -> Json<Vec<PeerPublicView>> {
    Json(st.peers.list_peers())
}

#[derive(Debug, Deserialize)]
struct PeerRevokeRequest {
    peer_id: String,
}

async fn peer_revoke(
    State(st): State<AppState>,
    Json(req): Json<PeerRevokeRequest>,
) -> axum::response::Response {
    match st.peers.revoke_peer(&req.peer_id) {
        Ok(v) => {
            st.audit_simple(
                None,
                &v.peer_id,
                "owner",
                "peer_revoke",
                0,
                "revoked",
                st.node_info.is_mock,
            );
            Json(v).into_response()
        }
        Err((c, m)) => err_resp(c, m),
    }
}

fn verify_peer_headers(
    st: &AppState,
    headers: &HeaderMap,
    method: &str,
    path: &str,
    body: &[u8],
    require_control: bool,
) -> Result<PeerPublicView, axum::response::Response> {
    let hdr = |k: &str| headers.get(k).and_then(|v| v.to_str().ok());
    let peer_id = hdr("X-Mgo-Peer-Id")
        .ok_or_else(|| err_resp(ErrorCode::PeerNotPaired, "missing X-Mgo-Peer-Id"))?;
    let ts = hdr("X-Mgo-Timestamp")
        .and_then(|v| v.parse::<u64>().ok())
        .ok_or_else(|| err_resp(ErrorCode::PeerNotAuthorized, "missing X-Mgo-Timestamp"))?;
    let nonce = hdr("X-Mgo-Nonce")
        .ok_or_else(|| err_resp(ErrorCode::PeerNotAuthorized, "missing X-Mgo-Nonce"))?;
    let sig = hdr("X-Mgo-Signature")
        .ok_or_else(|| err_resp(ErrorCode::PeerNotAuthorized, "missing X-Mgo-Signature"))?;
    st.peers
        .verify_authenticated_request(peer_id, ts, nonce, method, path, body, sig, require_control)
        .map_err(|(c, m)| err_resp(c, m))
}

async fn peer_remote_devices(
    State(st): State<AppState>,
    headers: HeaderMap,
) -> axum::response::Response {
    if let Err(resp) = verify_peer_headers(
        &st,
        &headers,
        "GET",
        "/api/v2/peer/remote/devices",
        b"",
        false,
    ) {
        return resp;
    }
    Json(serde_json::json!({ "devices": st.backend.discover_local_only().await })).into_response()
}

async fn peer_remote_observe(
    State(st): State<AppState>,
    Path(device_id): Path<String>,
    headers: HeaderMap,
) -> axum::response::Response {
    let path = format!("/api/v2/peer/remote/observe/{device_id}");
    if let Err(resp) = verify_peer_headers(&st, &headers, "GET", &path, b"", false) {
        return resp;
    }
    match build_observe_snapshot(&st, &device_id, st.node_info.is_mock).await {
        Ok(snap) => Json(snap).into_response(),
        Err(e) => err_resp(e.error_code(), e.to_string()),
    }
}

#[derive(Debug, Deserialize)]
struct RemoteActionPayload {
    device_id: String,
    action: Action,
    #[serde(default)]
    app_id: Option<String>,
    #[serde(default)]
    approval_token: Option<ApprovalToken>,
    #[serde(default)]
    simulate_unknown: bool,
}

async fn peer_remote_action(
    State(st): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> axum::response::Response {
    let peer = match verify_peer_headers(
        &st,
        &headers,
        "POST",
        "/api/v2/peer/remote/action",
        &body,
        true,
    ) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    let req: RemoteActionPayload = match serde_json::from_slice(&body) {
        Ok(r) => r,
        Err(e) => {
            return err_resp(
                ErrorCode::InvalidInput,
                format!("invalid remote action JSON: {e}"),
            );
        }
    };
    let actor = format!("remote:{}", peer.peer_id);
    if let Err(e) = st.sessions.assert_not_human_controlled(&req.device_id) {
        st.audit_action(
            None,
            &req.device_id,
            &actor,
            "remote_action_blocked_human",
            0,
            None,
            &req.action,
            "not_sent:HUMAN_CONTROL_ACTIVE",
            st.node_info.is_mock,
        );
        return err_resp(e.code, e.message);
    }
    if let Err((code, reason)) = st.policy.evaluate(
        &req.device_id,
        req.app_id.as_deref(),
        &req.action,
        req.approval_token.as_ref(),
    ) {
        st.audit_action(
            None,
            &req.device_id,
            &actor,
            "remote_action_blocked_high_risk",
            0,
            None,
            &req.action,
            "not_sent:APPROVAL_REQUIRED",
            st.node_info.is_mock,
        );
        return err_resp(code, reason);
    }
    let outcome =
        execute_and_verify(&st, &req.device_id, &req.action, req.simulate_unknown, None).await;
    st.audit_action(
        None,
        &req.device_id,
        &actor,
        "remote_action",
        0,
        None,
        &req.action,
        outcome_tag(&outcome),
        st.node_info.is_mock,
    );
    let status = match &outcome {
        ActionOutcome::NotSent { code, .. } => code_to_status(*code),
        _ => StatusCode::OK,
    };
    (status, Json(serde_json::json!({ "outcome": outcome }))).into_response()
}

// ---------- Live Mirror WebSocket ----------

async fn ws_mirror(
    ws: WebSocketUpgrade,
    State(st): State<AppState>,
    Path(id): Path<Uuid>,
) -> axum::response::Response {
    match st.sessions.get_session(id) {
        Ok(v) => ws.on_upgrade(move |socket| handle_mirror_socket(socket, st, v)),
        Err(e) => err_resp(e.code, e.message),
    }
}

async fn handle_mirror_socket(socket: WebSocket, st: AppState, view: SessionView) {
    let Ok(stream) = st.backend.start_stream(&view.device_id).await else {
        return;
    };
    let (mut ws_tx, mut ws_rx) = socket.split();
    let init = serde_json::json!({
        "type": "init", "session_id": view.session_id, "device_id": view.device_id,
        "codec": stream.codec, "width": stream.width, "height": stream.height,
        "is_mock": view.is_mock, "owner": view.owner, "fence_epoch": view.fence_epoch,
    });
    if ws_tx
        .send(Message::Text(init.to_string().into()))
        .await
        .is_err()
    {
        return;
    }
    if let Some(cfg_pkt) = stream.initial_config
        && ws_tx
            .send(Message::Binary(cfg_pkt.to_ws_binary().into()))
            .await
            .is_err()
    {
        return;
    }
    let mut rx = stream.rx;
    loop {
        tokio::select! {
            frame = rx.recv() => match frame {
                Ok(pkt) => if ws_tx.send(Message::Binary(pkt.to_ws_binary().into())).await.is_err() { break; },
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => break,
            },
            incoming = ws_rx.next() => match incoming {
                Some(Ok(Message::Text(txt))) => {
                    if let Ok(event) = serde_json::from_str::<HumanInputEvent>(&txt)
                        && let Ok((updated, was_ai)) = st.sessions.human_input_preempt(view.session_id, "ws_human_input")
                    {
                        let _ = st.backend.inject_human_input(&view.device_id, &event).await;
                        let ev = if was_ai { "ws_human_preempt_input" } else { "ws_human_input" };
                        st.audit_simple(Some(view.session_id), &view.device_id, "human", ev, updated.fence_epoch, "injected", updated.is_mock);
                        let msg = serde_json::json!({ "type": "state", "owner": updated.owner, "fence_epoch": updated.fence_epoch, "is_mock": updated.is_mock });
                        if ws_tx.send(Message::Text(msg.to_string().into())).await.is_err() { break; }
                    }
                }
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn refuses_non_loopback_bind_address() {
        let err = start_daemon(DaemonConfig {
            bind_addr: SocketAddr::from(([0, 0, 0, 0], 17320)),
            mock: true,
            ..Default::default()
        })
        .await
        .err()
        .unwrap_or_default();
        assert!(err.contains("loopback-only"));
    }

    #[tokio::test]
    async fn observe_succeeds_while_human_holds_control() {
        let state = AppState::from_config(&DaemonConfig {
            mock: true,
            ..Default::default()
        });
        let s = state.sessions.open_session("mock-android-01", true);
        state
            .sessions
            .human_takeover(s.session_id, "owner_active")
            .unwrap();
        let snap = build_observe_snapshot(&state, "mock-android-01", true)
            .await
            .unwrap();
        assert!(
            snap.is_mock && snap.width == 360 && snap.height == 640 && snap.png_base64.is_some()
        );
    }
}
