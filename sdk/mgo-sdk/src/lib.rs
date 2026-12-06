//! Versioned external SDK/API for mgo Phase 1.
//!
//! This package is a presentation mapping over [`mgo_harness`], which is itself
//! a presentation mapping over the frozen WP1 protocol. The SDK owns no
//! authority: it creates no claim, session, lease, grant, idempotency key, or
//! fence epoch, synthesises no credential, and never retries an uncertain
//! delivery.
//!
//! # Public surface
//!
//! The stable surface is exactly what this crate re-exports plus the methods on
//! [`MgoSdk`]. It is versioned by [`SDK_API_VERSION`] and follows the policy in
//! [`VERSIONING_POLICY`]. Re-exported frozen WP1 types keep their own
//! `schema_version`; this crate does not wrap or reinterpret them.
//!
//! # Operation vocabulary
//!
//! The SDK exposes the same vocabulary as the MCP, CLI and Skill surfaces:
//! discover, negotiate, session, lease, observe, act, confirm effect, takeover,
//! fence, release, audit, recover. [`Operation::ALL`] names them and
//! [`Operation::mapping`] states which request each one uses.
//!
//! # Delivery and effects
//!
//! [`SdkError::retry_permitted`] is true only for a retryable error that was
//! provably not sent. An unknown delivery is never retried: reconcile by the
//! stable operation or request identity and re-read authoritative state. Effect
//! confirmation is never inferred from a transport success; read the
//! [`OperationOutcome`] carried by an operation result.

#![forbid(unsafe_code)]

use std::{fmt, time::Duration};

pub use mgo_core::phase1::human::HumanTakeoverRequest;
pub use mgo_core::phase1::identity::{CorrelationId, OperationId, RequestId};
pub use mgo_core::phase1::{
    ActionEnvelope, CancelRequest, CompatibilityWindow, DeviceId, EmergencyFenceRequest, ErrorCode,
    OperationOutcome, ProtocolVersion, TargetObservation, TargetSession,
};
pub use mgo_harness::desktop::{
    DESKTOP_API_VERSION, DesktopApiRoute, DesktopTcpTransport, MAX_DESKTOP_API_TIMEOUT_MS,
    desktop_transport_from_env,
};
pub use mgo_harness::phase1::{
    DEFAULT_PHONE_API_TIMEOUT_MS, PHONE_API_VERSION, PhoneApiRoute, TcpTransport,
    tcp_transport_from_env,
};
pub use mgo_harness::{
    AdapterError, CommonClient, DeliveryDisposition, MAX_REQUEST_BYTES, MAX_RESPONSE_BYTES,
    MAX_WAIT,
};
pub use mgo_protocol::phase1::{
    AcquireLeaseRequest, AuditSummaryReply, AuditSummaryRequest, ClientRequest, DiscoveryReply,
    DiscoveryRequest, NegotiationRequest, ProtocolEnvelope, ReleaseHumanGrantRequest,
    ReleaseLeaseRequest, RenewLeaseRequest, ResponseBody, ResponseData, ServerResponse,
    SnapshotUiTreeRequest,
};

use mgo_harness::{SdkClient, desktop, envelope, invoke_checked, phase1};

/// Semantic version of the SDK's public API.
pub const SDK_API_VERSION: ProtocolVersion = ProtocolVersion::new(1, 0);

/// Conservative default timeout for one desktop API call. The daemon's own
/// accepted maximum is [`MAX_DESKTOP_API_TIMEOUT_MS`]; a caller may pass any
/// positive timeout up to that maximum.
pub const DEFAULT_DESKTOP_API_TIMEOUT_MS: u64 = 3_000;

/// Package version from `Cargo.toml`.
pub const SDK_PACKAGE_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Versioning policy for this package.
///
/// * The major version of [`SDK_API_VERSION`] tracks the frozen WP1 protocol
///   major. A change to a re-exported WP1 type is a WP1 contract change, not an
///   SDK change.
/// * Within a major, additive methods and additive re-exports are minor
///   releases. Removing or changing the meaning of an existing method, type, or
///   error field is a major release.
/// * An unknown delivery is never a success and never becomes retryable through
///   a minor release.
/// * `mgo-sdk` is not published to a registry in this phase; consumers use a
///   pinned path or git dependency at the commit they audited.
pub const VERSIONING_POLICY: &str =
    "semver; major tracks WP1; additive within a major; no retry of unknown delivery";

/// The twelve operations every mgo surface exposes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Operation {
    Discover,
    Negotiate,
    Session,
    Lease,
    Observe,
    Act,
    ConfirmEffect,
    Takeover,
    Fence,
    Release,
    Audit,
    Recover,
}

impl Operation {
    pub const ALL: [Self; 12] = [
        Self::Discover,
        Self::Negotiate,
        Self::Session,
        Self::Lease,
        Self::Observe,
        Self::Act,
        Self::ConfirmEffect,
        Self::Takeover,
        Self::Fence,
        Self::Release,
        Self::Audit,
        Self::Recover,
    ];

    pub const fn name(self) -> &'static str {
        match self {
            Self::Discover => "discover",
            Self::Negotiate => "negotiate",
            Self::Session => "session",
            Self::Lease => "lease",
            Self::Observe => "observe",
            Self::Act => "act",
            Self::ConfirmEffect => "confirm_effect",
            Self::Takeover => "takeover",
            Self::Fence => "fence",
            Self::Release => "release",
            Self::Audit => "audit",
            Self::Recover => "recover",
        }
    }

    /// How this SDK expresses the operation.
    pub const fn mapping(self) -> &'static str {
        match self {
            Self::Discover => "MgoSdk::discover",
            Self::Negotiate => "MgoSdk::negotiate",
            Self::Session => "MgoSdk::session",
            Self::Lease => "MgoSdk::acquire_lease / renew_lease / release_lease",
            Self::Observe => "MgoSdk::observe / observe_target",
            Self::Act => "MgoSdk::act / cancel",
            Self::ConfirmEffect => "confirm_effect over an operation result",
            Self::Takeover => "MgoSdk::takeover",
            Self::Fence => "MgoSdk::fence",
            Self::Release => "MgoSdk::release_grant",
            Self::Audit => "MgoSdk::audit",
            Self::Recover => "MgoSdk::phone(PhoneApiRoute::Recover, ...)",
        }
    }
}

/// A stable SDK error. It carries only the protocol taxonomy, a retryability
/// flag, and the delivery disposition. It never carries action text, a
/// credential, a raw device identifier, or a backend diagnostic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SdkError {
    code: ErrorCode,
    retryable: bool,
    delivery: DeliveryDisposition,
}

impl SdkError {
    pub fn code(&self) -> ErrorCode {
        self.code
    }

    pub fn retryable(&self) -> bool {
        self.retryable
    }

    pub fn delivery(&self) -> DeliveryDisposition {
        self.delivery.clone()
    }

    /// Retry only a retryable error that was provably not sent.
    pub fn retry_permitted(&self) -> bool {
        self.retryable && self.delivery == DeliveryDisposition::NotSent
    }

    /// True when the caller must reconcile by stable identity instead of
    /// resending.
    pub fn reconciliation_required(&self) -> bool {
        self.delivery == DeliveryDisposition::Unknown
    }

    pub fn reconciliation_hint(&self) -> Option<&'static str> {
        self.reconciliation_required().then_some(
            "Outcome unknown. Reconcile by operation id or idempotency key and re-read authoritative state; do not resend blindly.",
        )
    }
}

impl From<AdapterError> for SdkError {
    fn from(error: AdapterError) -> Self {
        Self {
            code: error.code,
            retryable: error.retryable,
            delivery: error.delivery,
        }
    }
}

impl fmt::Display for SdkError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{} (retryable={}, delivery={:?})",
            self.code.as_str(),
            self.retryable,
            self.delivery
        )
    }
}

impl std::error::Error for SdkError {}

/// The external SDK facade.
///
/// `C` is any [`CommonClient`]: the production transport, an MCP adapter, or a
/// caller's own authenticated transport. The SDK adds no authority of its own.
#[derive(Clone)]
pub struct MgoSdk<C: CommonClient> {
    client: SdkClient<C>,
}

impl<C: CommonClient> MgoSdk<C> {
    pub fn new(client: C) -> Self {
        Self {
            client: SdkClient(client),
        }
    }

    pub fn api_version(&self) -> ProtocolVersion {
        SDK_API_VERSION
    }

    pub fn client(&self) -> &C {
        &self.client.0
    }

    /// Forward one already-built frozen request. No claim, lease, grant, or
    /// fence epoch is created here.
    pub fn call(
        &self,
        request_id: RequestId,
        correlation_id: CorrelationId,
        request: ClientRequest,
    ) -> Result<ServerResponse, SdkError> {
        let request = envelope(request_id, correlation_id, request, SDK_API_VERSION);
        invoke_checked(&self.client.0, &request).map_err(SdkError::from)
    }

    pub fn negotiate(
        &self,
        request_id: RequestId,
        correlation_id: CorrelationId,
        client_version: ProtocolVersion,
        client_window: CompatibilityWindow,
    ) -> Result<ServerResponse, SdkError> {
        self.call(
            request_id,
            correlation_id,
            ClientRequest::Negotiate {
                request: NegotiationRequest {
                    client_version,
                    client_window,
                },
            },
        )
    }

    pub fn discover(
        &self,
        request_id: RequestId,
        correlation_id: CorrelationId,
        request: DiscoveryRequest,
    ) -> Result<ServerResponse, SdkError> {
        self.call(
            request_id,
            correlation_id,
            ClientRequest::DiscoverTargets { request },
        )
    }

    pub fn session(
        &self,
        request_id: RequestId,
        correlation_id: CorrelationId,
        device_id: DeviceId,
    ) -> Result<ServerResponse, SdkError> {
        self.call(
            request_id,
            correlation_id,
            ClientRequest::GetSession { device_id },
        )
    }

    pub fn acquire_lease(
        &self,
        request_id: RequestId,
        correlation_id: CorrelationId,
        request: AcquireLeaseRequest,
    ) -> Result<ServerResponse, SdkError> {
        self.call(
            request_id,
            correlation_id,
            ClientRequest::AcquireLease { request },
        )
    }

    pub fn renew_lease(
        &self,
        request_id: RequestId,
        correlation_id: CorrelationId,
        request: RenewLeaseRequest,
    ) -> Result<ServerResponse, SdkError> {
        self.call(
            request_id,
            correlation_id,
            ClientRequest::RenewLease { request },
        )
    }

    pub fn release_lease(
        &self,
        request_id: RequestId,
        correlation_id: CorrelationId,
        request: ReleaseLeaseRequest,
    ) -> Result<ServerResponse, SdkError> {
        self.call(
            request_id,
            correlation_id,
            ClientRequest::ReleaseLease { request },
        )
    }

    pub fn observe(
        &self,
        request_id: RequestId,
        correlation_id: CorrelationId,
        request: SnapshotUiTreeRequest,
    ) -> Result<ServerResponse, SdkError> {
        self.call(
            request_id,
            correlation_id,
            ClientRequest::SnapshotUiTree { request },
        )
    }

    pub fn observe_target(
        &self,
        request_id: RequestId,
        correlation_id: CorrelationId,
        observation: TargetObservation,
    ) -> Result<ServerResponse, SdkError> {
        self.call(
            request_id,
            correlation_id,
            ClientRequest::ObserveTarget { observation },
        )
    }

    pub fn act(
        &self,
        request_id: RequestId,
        correlation_id: CorrelationId,
        action: ActionEnvelope,
    ) -> Result<ServerResponse, SdkError> {
        self.call(
            request_id,
            correlation_id,
            ClientRequest::SubmitAction { action },
        )
    }

    pub fn cancel(
        &self,
        request_id: RequestId,
        correlation_id: CorrelationId,
        request: CancelRequest,
    ) -> Result<ServerResponse, SdkError> {
        self.call(
            request_id,
            correlation_id,
            ClientRequest::Cancel { request },
        )
    }

    pub fn takeover(
        &self,
        request_id: RequestId,
        correlation_id: CorrelationId,
        request: HumanTakeoverRequest,
    ) -> Result<ServerResponse, SdkError> {
        self.call(
            request_id,
            correlation_id,
            ClientRequest::HumanTakeover { request },
        )
    }

    pub fn fence(
        &self,
        request_id: RequestId,
        correlation_id: CorrelationId,
        request: EmergencyFenceRequest,
    ) -> Result<ServerResponse, SdkError> {
        self.call(
            request_id,
            correlation_id,
            ClientRequest::EmergencyFence { request },
        )
    }

    pub fn release_grant(
        &self,
        request_id: RequestId,
        correlation_id: CorrelationId,
        request: ReleaseHumanGrantRequest,
    ) -> Result<ServerResponse, SdkError> {
        self.call(
            request_id,
            correlation_id,
            ClientRequest::ReleaseHumanGrant { request },
        )
    }

    pub fn audit(
        &self,
        request_id: RequestId,
        correlation_id: CorrelationId,
        request: AuditSummaryRequest,
    ) -> Result<ServerResponse, SdkError> {
        self.call(
            request_id,
            correlation_id,
            ClientRequest::GetAuditSummary { request },
        )
    }

    /// Invoke one of the eight daemon-local phone routes. `recover` uses this
    /// path because it is not a WP1 wire operation.
    ///
    /// This always sends [`PHONE_API_VERSION`]. Use
    /// [`Self::phone_with_api_version`] to probe a different version; an
    /// unsupported version is refused locally, before any bytes are sent.
    pub fn phone(
        &self,
        route: PhoneApiRoute,
        request_id: RequestId,
        correlation_id: CorrelationId,
        body: &serde_json::Value,
        timeout: Duration,
    ) -> Result<serde_json::Value, SdkError> {
        self.phone_with_api_version(
            route,
            request_id,
            correlation_id,
            PHONE_API_VERSION,
            body,
            timeout,
        )
    }

    /// Invoke one phone route with an explicit API version.
    ///
    /// An unsupported `api_version` is refused with
    /// [`ErrorCode::ProtocolVersionIncompatible`], `retryable == false` and
    /// `delivery == NotSent`, so the caller can tell a version refusal from a
    /// transport failure. This is additive: [`Self::phone`] keeps its
    /// version-pinned signature.
    pub fn phone_with_api_version(
        &self,
        route: PhoneApiRoute,
        request_id: RequestId,
        correlation_id: CorrelationId,
        api_version: &str,
        body: &serde_json::Value,
        timeout: Duration,
    ) -> Result<serde_json::Value, SdkError> {
        phase1::invoke_phone_checked(
            &self.client.0,
            route,
            &request_id,
            &correlation_id,
            api_version,
            body,
            timeout,
        )
        .map_err(SdkError::from)
    }

    /// Invoke one of the twelve daemon-local desktop routes.
    ///
    /// The `body` is the route's inner `request` object; the SDK builds the
    /// closed `op`/`api_version`/`request_id`/`correlation_id`/`request`
    /// envelope around it. This always sends [`DESKTOP_API_VERSION`]. Use
    /// [`Self::desktop_with_api_version`] to probe a different version; an
    /// unsupported version is refused locally, before any bytes are sent.
    ///
    /// A successful route returns the daemon authority outcome as JSON. A
    /// refusal returns [`SdkError`] with the daemon's stable error code and
    /// `delivery == ResponseReceived`; a pre-transport refusal returns
    /// `retryable == false` and `delivery == NotSent`. The desktop transport
    /// cannot serve the phone protocol and vice versa.
    pub fn desktop(
        &self,
        route: DesktopApiRoute,
        request_id: RequestId,
        correlation_id: CorrelationId,
        body: &serde_json::Value,
        timeout: Duration,
    ) -> Result<serde_json::Value, SdkError> {
        self.desktop_with_api_version(
            route,
            request_id,
            correlation_id,
            DESKTOP_API_VERSION,
            body,
            timeout,
        )
    }

    /// Invoke one desktop route with an explicit API version.
    ///
    /// An unsupported `api_version` is refused with
    /// [`ErrorCode::ProtocolVersionIncompatible`], `retryable == false` and
    /// `delivery == NotSent`, so the caller can tell a version refusal from a
    /// transport failure. This is additive: [`Self::desktop`] keeps its
    /// version-pinned signature, mirroring [`Self::phone_with_api_version`].
    pub fn desktop_with_api_version(
        &self,
        route: DesktopApiRoute,
        request_id: RequestId,
        correlation_id: CorrelationId,
        api_version: &str,
        body: &serde_json::Value,
        timeout: Duration,
    ) -> Result<serde_json::Value, SdkError> {
        desktop::invoke_desktop_checked(
            &self.client.0,
            route,
            &request_id,
            &correlation_id,
            api_version,
            body,
            timeout,
        )
        .map_err(|error| SdkError::from(error.error))
    }
}

/// Read the effect an authoritative operation result reports.
///
/// Returns `None` when the response carries no operation result, so a transport
/// success is never mistaken for a confirmed effect. `ActionAccepted` is a
/// pending effect, not a completion.
pub fn confirm_effect(response: &ServerResponse) -> Option<OperationOutcome> {
    match &response.body {
        ResponseBody::Ok { data } => match data {
            ResponseData::Operation { result } => Some(result.outcome),
            ResponseData::ActionAccepted { .. } => Some(OperationOutcome::Pending),
            _ => None,
        },
        ResponseBody::Err { .. } => None,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use mgo_core::phase1::identity::RequestId;

    struct Echo;

    #[derive(Default)]
    struct DesktopRecording {
        calls: Mutex<Vec<DesktopApiRoute>>,
        reply: Mutex<Vec<u8>>,
    }

    impl DesktopRecording {
        fn with_reply(reply: serde_json::Value) -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
                reply: Mutex::new(serde_json::to_vec(&reply).unwrap()),
            }
        }

        fn calls(&self) -> Vec<DesktopApiRoute> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl CommonClient for DesktopRecording {
        fn invoke(
            &self,
            _request: &ProtocolEnvelope<ClientRequest>,
        ) -> Result<ServerResponse, AdapterError> {
            Err(AdapterError {
                code: ErrorCode::UnsupportedCapability,
                retryable: false,
                delivery: DeliveryDisposition::NotSent,
            })
        }

        fn invoke_desktop_route(
            &self,
            route: DesktopApiRoute,
            _request: &[u8],
            _timeout: Duration,
        ) -> Result<Vec<u8>, AdapterError> {
            self.calls.lock().unwrap().push(route);
            Ok(self.reply.lock().unwrap().clone())
        }
    }

    impl CommonClient for Echo {
        fn invoke(
            &self,
            request: &ProtocolEnvelope<ClientRequest>,
        ) -> Result<ServerResponse, AdapterError> {
            Ok(ServerResponse {
                version: request.version,
                request_id: request.request_id.clone(),
                correlation_id: request.correlation_id.clone(),
                body: ResponseBody::Ok {
                    data: ResponseData::Unit,
                },
            })
        }
    }

    fn ids() -> (RequestId, CorrelationId) {
        (
            RequestId::new("sdk-test-request").expect("request id"),
            CorrelationId::new("sdk-test-correlation").expect("correlation id"),
        )
    }

    #[test]
    fn every_operation_has_a_stable_name_and_mapping() {
        assert_eq!(Operation::ALL.len(), 12);
        for operation in Operation::ALL {
            assert!(!operation.name().is_empty());
            assert!(!operation.mapping().is_empty());
        }
    }

    #[test]
    fn sdk_forwards_without_creating_authority() {
        let sdk = MgoSdk::new(Echo);
        let (request_id, correlation_id) = ids();
        let response = sdk
            .session(
                request_id.clone(),
                correlation_id.clone(),
                DeviceId::new("device-1").expect("device id"),
            )
            .expect("session call");
        assert_eq!(response.request_id, request_id);
        assert_eq!(response.correlation_id, correlation_id);
    }

    #[test]
    fn unknown_delivery_is_never_retryable() {
        let error = SdkError::from(AdapterError {
            code: ErrorCode::OutcomeUnknown,
            retryable: true,
            delivery: DeliveryDisposition::Unknown,
        });
        assert!(!error.retry_permitted());
        assert!(error.reconciliation_required());
        assert!(error.reconciliation_hint().is_some());
        assert!(!error.to_string().contains("synthetic"));
    }

    #[test]
    fn unsent_retryable_error_is_retryable() {
        let error = SdkError::from(AdapterError {
            code: ErrorCode::BackendDisconnected,
            retryable: true,
            delivery: DeliveryDisposition::NotSent,
        });
        assert!(error.retry_permitted());
        assert!(!error.reconciliation_required());
    }

    #[test]
    fn transport_success_is_not_an_effect_confirmation() {
        let sdk = MgoSdk::new(Echo);
        let (request_id, correlation_id) = ids();
        let response = sdk
            .session(
                request_id,
                correlation_id,
                DeviceId::new("device-1").expect("device id"),
            )
            .expect("session call");
        assert_eq!(confirm_effect(&response), None);
    }

    #[test]
    fn desktop_forwards_the_route_and_outcome_through_the_sdk() {
        let client = DesktopRecording::with_reply(serde_json::json!({
            "api_version": DESKTOP_API_VERSION,
            "outcome": {"outcome": "recovered", "report": {}}
        }));
        let sdk = MgoSdk::new(client);
        let (request_id, correlation_id) = ids();
        let outcome = sdk
            .desktop(
                DesktopApiRoute::Recover,
                request_id,
                correlation_id,
                &serde_json::json!({}),
                Duration::from_millis(DEFAULT_DESKTOP_API_TIMEOUT_MS),
            )
            .expect("desktop recover call");
        assert_eq!(outcome["outcome"], "recovered");
        assert_eq!(sdk.client().calls(), vec![DesktopApiRoute::Recover]);
    }

    #[test]
    fn desktop_wrong_version_is_refused_before_transport() {
        let client = DesktopRecording::with_reply(serde_json::json!({
            "api_version": DESKTOP_API_VERSION,
            "outcome": {"outcome": "recovered", "report": {}}
        }));
        let sdk = MgoSdk::new(client);
        let (request_id, correlation_id) = ids();
        let error = sdk
            .desktop_with_api_version(
                DesktopApiRoute::Recover,
                request_id,
                correlation_id,
                "2",
                &serde_json::json!({}),
                Duration::from_millis(DEFAULT_DESKTOP_API_TIMEOUT_MS),
            )
            .unwrap_err();
        assert_eq!(error.code(), ErrorCode::ProtocolVersionIncompatible);
        assert!(!error.retryable());
        assert_eq!(error.delivery(), DeliveryDisposition::NotSent);
        assert!(sdk.client().calls().is_empty());
    }

    #[test]
    fn desktop_unknown_field_is_refused_before_transport() {
        let client = DesktopRecording::with_reply(serde_json::json!({
            "api_version": DESKTOP_API_VERSION,
            "outcome": {"outcome": "recovered", "report": {}}
        }));
        let sdk = MgoSdk::new(client);
        let (request_id, correlation_id) = ids();
        let error = sdk
            .desktop(
                DesktopApiRoute::Recover,
                request_id,
                correlation_id,
                &serde_json::json!({"unexpected": true}),
                Duration::from_millis(DEFAULT_DESKTOP_API_TIMEOUT_MS),
            )
            .unwrap_err();
        assert_eq!(error.code(), ErrorCode::InvalidRequest);
        assert!(!error.retryable());
        assert_eq!(error.delivery(), DeliveryDisposition::NotSent);
        assert!(sdk.client().calls().is_empty());
    }

    #[test]
    fn desktop_daemon_refusal_is_reported_as_response_received() {
        let client = DesktopRecording::with_reply(serde_json::json!({
            "api_version": DESKTOP_API_VERSION,
            "error": {
                "code": "human_action_not_authorized",
                "retryable": false,
                "message": "refused",
                "reason": "desktop_human_takeover_not_available"
            }
        }));
        let sdk = MgoSdk::new(client);
        let (request_id, correlation_id) = ids();
        let error = sdk
            .desktop(
                DesktopApiRoute::HumanTakeover,
                request_id,
                correlation_id,
                &serde_json::json!({}),
                Duration::from_millis(DEFAULT_DESKTOP_API_TIMEOUT_MS),
            )
            .unwrap_err();
        assert_eq!(error.code(), ErrorCode::HumanActionNotAuthorized);
        assert!(!error.retryable());
        assert_eq!(error.delivery(), DeliveryDisposition::ResponseReceived);
        assert_eq!(sdk.client().calls(), vec![DesktopApiRoute::HumanTakeover]);
    }
}
