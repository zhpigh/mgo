use crate::approval::{ApprovalRequiredInfo, ApprovalToken};
use crate::domain::{
    Action, DeviceDescriptor, ErrorCode, FramePacket, HumanInputEvent, LatencyStats, RgbaFrame,
    UiNode, VideoCodecKind,
};
use async_trait::async_trait;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use thiserror::Error;
use tokio::sync::{RwLock, broadcast};

#[derive(Debug, Error)]
pub enum BackendError {
    #[error("device not found: {0}")]
    DeviceNotFound(String),
    #[error("device unauthorized: {0}")]
    Unauthorized(String),
    #[error("device unavailable: {0}")]
    Unavailable(String),
    #[error("invalid input: {0}")]
    InvalidInput(String),
    #[error("peer error ({0:?}): {1}")]
    Peer(ErrorCode, String),
    #[error("approval required: {reason}")]
    ApprovalRequired {
        reason: String,
        approval: Option<Box<ApprovalRequiredInfo>>,
    },
    #[error("internal backend error: {0}")]
    Internal(String),
}

impl BackendError {
    pub fn error_code(&self) -> ErrorCode {
        match self {
            Self::DeviceNotFound(_) => ErrorCode::NotFound,
            Self::Unauthorized(_) => ErrorCode::DeviceUnauthorized,
            Self::Unavailable(_) => ErrorCode::DeviceUnavailable,
            Self::InvalidInput(_) => ErrorCode::InvalidInput,
            Self::Peer(c, _) => *c,
            Self::ApprovalRequired { .. } => ErrorCode::ApprovalRequired,
            Self::Internal(_) => ErrorCode::Internal,
        }
    }

    pub fn approval_info(&self) -> Option<&ApprovalRequiredInfo> {
        match self {
            Self::ApprovalRequired { approval, .. } => approval.as_deref(),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ActionExecResult {
    pub unknown_outcome: bool,
    pub detail: String,
}

impl ActionExecResult {
    pub fn ok(detail: impl Into<String>) -> Self {
        Self {
            unknown_outcome: false,
            detail: detail.into(),
        }
    }

    pub fn unknown(detail: impl Into<String>) -> Self {
        Self {
            unknown_outcome: true,
            detail: detail.into(),
        }
    }
}

pub struct StreamHandle {
    pub rx: broadcast::Receiver<FramePacket>,
    pub width: u32,
    pub height: u32,
    pub codec: VideoCodecKind,
    pub initial_config: Option<FramePacket>,
    pub initial_keyframe: Option<FramePacket>,
}

/// Unified control & observation trait shared by all 6 platforms, mobile self-control,
/// paired remote peers, and the explicit mock backend.
#[async_trait]
pub trait ControlBackend: Send + Sync {
    fn name(&self) -> &'static str;

    fn is_mock(&self) -> bool {
        false
    }

    fn is_remote(&self) -> bool {
        false
    }

    async fn discover(&self) -> Vec<DeviceDescriptor>;

    async fn start_stream(&self, device_id: &str) -> Result<StreamHandle, BackendError>;

    async fn stop_stream(&self, device_id: &str) -> Result<(), BackendError>;

    /// Stops every active stream owned by this backend during daemon shutdown.
    /// Backends that maintain stream registries or child processes override this
    /// so teardown never leaks tasks or subprocesses even without active sessions.
    async fn stop_all_streams(&self) -> usize {
        0
    }

    async fn latest_rgba(&self, device_id: &str) -> Result<RgbaFrame, BackendError>;

    /// Returns an RGBA frame guaranteed to be captured at or after `min_timestamp_ms`
    /// when supported by the backend (otherwise delegates to `latest_rgba`).
    async fn fresh_rgba_after(
        &self,
        device_id: &str,
        _min_timestamp_ms: u64,
    ) -> Result<RgbaFrame, BackendError> {
        self.latest_rgba(device_id).await
    }

    async fn ui_tree(&self, device_id: &str) -> Result<Vec<UiNode>, BackendError>;

    async fn inject_human_input(
        &self,
        device_id: &str,
        event: &HumanInputEvent,
    ) -> Result<(), BackendError>;

    /// Fast-path human text / clipboard paste injection (skips heavy pre-flight checks when
    /// the live control transport is already warm). Defaults to `execute_action(Action::Text)`
    /// and converts `ActionExecResult::unknown_outcome` into an explicit error so failures are
    /// never silently swallowed.
    async fn inject_human_text(&self, device_id: &str, text: &str) -> Result<(), BackendError> {
        let res = self
            .execute_action(
                device_id,
                &Action::Text {
                    text: text.to_string(),
                },
                false,
            )
            .await?;
        if res.unknown_outcome {
            return Err(BackendError::Unavailable(format!(
                "text injection outcome unknown: {}",
                res.detail
            )));
        }
        Ok(())
    }

    async fn execute_action(
        &self,
        device_id: &str,
        action: &Action,
        simulate_unknown: bool,
    ) -> Result<ActionExecResult, BackendError>;

    /// Executes an action with optional high-risk `app_id` context and a caller-supplied
    /// [`ApprovalToken`]. Remote peer backends forward these inside the ChaCha20-Poly1305 AEAD
    /// encrypted peer RPC body so the target node remains the sole approval authority.
    async fn execute_action_with_approval(
        &self,
        device_id: &str,
        action: &Action,
        app_id: Option<&str>,
        approval_token: Option<&ApprovalToken>,
        simulate_unknown: bool,
    ) -> Result<ActionExecResult, BackendError> {
        let _ = (app_id, approval_token);
        self.execute_action(device_id, action, simulate_unknown)
            .await
    }

    async fn latency_stats(&self, device_id: &str) -> LatencyStats;
}

/// Routes all local, attached, mobile-self, paired-remote, and mock devices
/// under one unified `MgoNode` backend surface.
pub struct CompositeBackend {
    backends: Vec<Arc<dyn ControlBackend>>,
    device_index: RwLock<HashMap<String, usize>>,
    active_stream_devices: RwLock<HashSet<String>>,
}

impl CompositeBackend {
    pub fn new(backends: Vec<Arc<dyn ControlBackend>>) -> Self {
        Self {
            backends,
            device_index: RwLock::new(HashMap::new()),
            active_stream_devices: RwLock::new(HashSet::new()),
        }
    }

    /// Stops every active stream tracked across all child backends during daemon shutdown.
    pub async fn shutdown_all_streams(&self) -> usize {
        let tracked: Vec<String> = {
            let mut set = self.active_stream_devices.write().await;
            set.drain().collect()
        };
        let mut stopped = 0usize;
        for device_id in tracked {
            if let Ok(backend) = self.resolve(&device_id).await
                && backend.stop_stream(&device_id).await.is_ok()
            {
                stopped += 1;
            }
        }
        for backend in &self.backends {
            stopped += backend.stop_all_streams().await;
        }
        stopped
    }

    pub async fn discover_all(&self) -> Vec<DeviceDescriptor> {
        let mut all = Vec::new();
        let mut index = HashMap::new();
        for (i, backend) in self.backends.iter().enumerate() {
            let devices = backend.discover().await;
            for dev in devices {
                index.insert(dev.id.clone(), i);
                all.push(dev);
            }
        }
        *self.device_index.write().await = index;
        all
    }

    /// Discovers only local/attached devices (excluding `RemotePeerBackend`) to prevent
    /// recursive cross-peer discovery cycles when exporting devices to paired peers.
    pub async fn discover_local_only(&self) -> Vec<DeviceDescriptor> {
        let mut all = Vec::new();
        for backend in &self.backends {
            if backend.is_remote() {
                continue;
            }
            all.extend(backend.discover().await);
        }
        all
    }

    pub async fn get_device(&self, device_id: &str) -> Option<DeviceDescriptor> {
        let all = self.discover_all().await;
        all.into_iter().find(|d| d.id == device_id)
    }

    /// Returns `true` if `device_id` routes to a remote peer backend (`ControlBackend::is_remote`).
    pub async fn is_remote_device(&self, device_id: &str) -> bool {
        self.resolve(device_id)
            .await
            .is_ok_and(|backend| backend.is_remote())
    }

    async fn resolve(&self, device_id: &str) -> Result<Arc<dyn ControlBackend>, BackendError> {
        if let Some(&idx) = self.device_index.read().await.get(device_id) {
            return Ok(Arc::clone(&self.backends[idx]));
        }
        let _ = self.discover_all().await;
        if let Some(&idx) = self.device_index.read().await.get(device_id) {
            return Ok(Arc::clone(&self.backends[idx]));
        }
        Err(BackendError::DeviceNotFound(device_id.to_string()))
    }
}

#[async_trait]
impl ControlBackend for CompositeBackend {
    fn name(&self) -> &'static str {
        "composite"
    }

    fn is_mock(&self) -> bool {
        self.backends.iter().any(|b| b.is_mock())
    }

    async fn discover(&self) -> Vec<DeviceDescriptor> {
        self.discover_all().await
    }

    async fn start_stream(&self, device_id: &str) -> Result<StreamHandle, BackendError> {
        let handle = self
            .resolve(device_id)
            .await?
            .start_stream(device_id)
            .await?;
        self.active_stream_devices
            .write()
            .await
            .insert(device_id.to_string());
        Ok(handle)
    }

    async fn stop_stream(&self, device_id: &str) -> Result<(), BackendError> {
        self.active_stream_devices.write().await.remove(device_id);
        self.resolve(device_id).await?.stop_stream(device_id).await
    }

    async fn stop_all_streams(&self) -> usize {
        self.shutdown_all_streams().await
    }

    async fn latest_rgba(&self, device_id: &str) -> Result<RgbaFrame, BackendError> {
        self.resolve(device_id).await?.latest_rgba(device_id).await
    }

    async fn fresh_rgba_after(
        &self,
        device_id: &str,
        min_timestamp_ms: u64,
    ) -> Result<RgbaFrame, BackendError> {
        self.resolve(device_id)
            .await?
            .fresh_rgba_after(device_id, min_timestamp_ms)
            .await
    }

    async fn ui_tree(&self, device_id: &str) -> Result<Vec<UiNode>, BackendError> {
        self.resolve(device_id).await?.ui_tree(device_id).await
    }

    async fn inject_human_input(
        &self,
        device_id: &str,
        event: &HumanInputEvent,
    ) -> Result<(), BackendError> {
        self.resolve(device_id)
            .await?
            .inject_human_input(device_id, event)
            .await
    }

    async fn inject_human_text(&self, device_id: &str, text: &str) -> Result<(), BackendError> {
        self.resolve(device_id)
            .await?
            .inject_human_text(device_id, text)
            .await
    }

    async fn execute_action(
        &self,
        device_id: &str,
        action: &Action,
        simulate_unknown: bool,
    ) -> Result<ActionExecResult, BackendError> {
        self.resolve(device_id)
            .await?
            .execute_action(device_id, action, simulate_unknown)
            .await
    }

    async fn execute_action_with_approval(
        &self,
        device_id: &str,
        action: &Action,
        app_id: Option<&str>,
        approval_token: Option<&ApprovalToken>,
        simulate_unknown: bool,
    ) -> Result<ActionExecResult, BackendError> {
        self.resolve(device_id)
            .await?
            .execute_action_with_approval(
                device_id,
                action,
                app_id,
                approval_token,
                simulate_unknown,
            )
            .await
    }

    async fn latency_stats(&self, device_id: &str) -> LatencyStats {
        match self.resolve(device_id).await {
            Ok(b) => b.latency_stats(device_id).await,
            Err(_) => LatencyStats::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{ConnectionState, DeviceCapabilities, Platform, TargetKind};
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct UnknownTextBackend {
        execute_calls: AtomicUsize,
    }

    #[async_trait]
    impl ControlBackend for UnknownTextBackend {
        fn name(&self) -> &'static str {
            "unknown_text"
        }

        async fn discover(&self) -> Vec<DeviceDescriptor> {
            vec![DeviceDescriptor {
                id: "test:unknown".into(),
                name: "Unknown Text Device".into(),
                platform: Platform::Android,
                target_kind: TargetKind::AttachedPhone,
                state: ConnectionState::Ready,
                is_mock: true,
                width: 1080,
                height: 2400,
                node_id: "node-1".into(),
                remote_peer_id: None,
                capabilities: DeviceCapabilities {
                    text_input: true,
                    ..DeviceCapabilities::default()
                },
                detail: None,
                display_corner_radii_px: None,
            }]
        }

        async fn start_stream(&self, _device_id: &str) -> Result<StreamHandle, BackendError> {
            Err(BackendError::Unavailable("not implemented".into()))
        }

        async fn stop_stream(&self, _device_id: &str) -> Result<(), BackendError> {
            Ok(())
        }

        async fn latest_rgba(&self, _device_id: &str) -> Result<RgbaFrame, BackendError> {
            Err(BackendError::Unavailable("not implemented".into()))
        }

        async fn ui_tree(&self, _device_id: &str) -> Result<Vec<UiNode>, BackendError> {
            Ok(Vec::new())
        }

        async fn inject_human_input(
            &self,
            _device_id: &str,
            _event: &HumanInputEvent,
        ) -> Result<(), BackendError> {
            Ok(())
        }

        async fn execute_action(
            &self,
            _device_id: &str,
            _action: &Action,
            _simulate_unknown: bool,
        ) -> Result<ActionExecResult, BackendError> {
            self.execute_calls.fetch_add(1, Ordering::SeqCst);
            Ok(ActionExecResult::unknown("clipboard ack timed out"))
        }

        async fn latency_stats(&self, _device_id: &str) -> LatencyStats {
            LatencyStats::default()
        }
    }

    struct FastTextBackend {
        fast_text_calls: AtomicUsize,
        execute_calls: AtomicUsize,
    }

    #[async_trait]
    impl ControlBackend for FastTextBackend {
        fn name(&self) -> &'static str {
            "fast_text"
        }

        async fn discover(&self) -> Vec<DeviceDescriptor> {
            vec![DeviceDescriptor {
                id: "test:fast".into(),
                name: "Fast Text Device".into(),
                platform: Platform::Ios,
                target_kind: TargetKind::AttachedPhone,
                state: ConnectionState::Ready,
                is_mock: true,
                width: 1170,
                height: 2532,
                node_id: "node-1".into(),
                remote_peer_id: None,
                capabilities: DeviceCapabilities {
                    text_input: true,
                    ..DeviceCapabilities::default()
                },
                detail: None,
                display_corner_radii_px: None,
            }]
        }

        async fn start_stream(&self, _device_id: &str) -> Result<StreamHandle, BackendError> {
            Err(BackendError::Unavailable("not implemented".into()))
        }

        async fn stop_stream(&self, _device_id: &str) -> Result<(), BackendError> {
            Ok(())
        }

        async fn latest_rgba(&self, _device_id: &str) -> Result<RgbaFrame, BackendError> {
            Err(BackendError::Unavailable("not implemented".into()))
        }

        async fn ui_tree(&self, _device_id: &str) -> Result<Vec<UiNode>, BackendError> {
            Ok(Vec::new())
        }

        async fn inject_human_input(
            &self,
            _device_id: &str,
            _event: &HumanInputEvent,
        ) -> Result<(), BackendError> {
            Ok(())
        }

        async fn inject_human_text(
            &self,
            _device_id: &str,
            _text: &str,
        ) -> Result<(), BackendError> {
            self.fast_text_calls.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }

        async fn execute_action(
            &self,
            _device_id: &str,
            _action: &Action,
            _simulate_unknown: bool,
        ) -> Result<ActionExecResult, BackendError> {
            self.execute_calls.fetch_add(1, Ordering::SeqCst);
            Ok(ActionExecResult::ok("fallback"))
        }

        async fn latency_stats(&self, _device_id: &str) -> LatencyStats {
            LatencyStats::default()
        }
    }

    #[tokio::test]
    async fn composite_and_default_inject_human_text_forward_fast_path_and_fail_closed_on_unknown()
    {
        let unknown = Arc::new(UnknownTextBackend {
            execute_calls: AtomicUsize::new(0),
        });
        let fast = Arc::new(FastTextBackend {
            fast_text_calls: AtomicUsize::new(0),
            execute_calls: AtomicUsize::new(0),
        });
        let composite = CompositeBackend::new(vec![
            Arc::clone(&unknown) as Arc<dyn ControlBackend>,
            Arc::clone(&fast) as Arc<dyn ControlBackend>,
        ]);

        // 1. Default `inject_human_text` converts `ActionExecResult::unknown` into explicit error.
        let err = composite
            .inject_human_text("test:unknown", "你好")
            .await
            .expect_err("unknown_outcome must fail closed instead of being swallowed");
        assert!(
            matches!(err, BackendError::Unavailable(m) if m.contains("clipboard ack timed out"))
        );
        assert_eq!(unknown.execute_calls.load(Ordering::SeqCst), 1);

        // 2. `CompositeBackend::inject_human_text` routes directly to child's fast `inject_human_text`.
        composite
            .inject_human_text("test:fast", "hello")
            .await
            .expect("fast text ok");
        assert_eq!(fast.fast_text_calls.load(Ordering::SeqCst), 1);
        assert_eq!(fast.execute_calls.load(Ordering::SeqCst), 0);
    }
}
