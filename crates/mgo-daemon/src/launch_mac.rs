//! One local process, one authorized USB target, one deliberately requested package.
//! No network listener, arbitrary shell, caller-supplied grants, or mock fallback.
use mgo_backend_android::transport::launch::UsbLaunch;
use mgo_backend_android::{AndroidError, AndroidFrame};
use mgo_core::phase1::{
    capability::{EvidenceKind, EvidenceReference, Sha256},
    identity::{StreamId, SubscriptionId, SurfaceTokenId, TransformGeneration},
    observation::{
        DisplayTransform, FrameDeliveryToken, FrameMetadata, FrameSubscriptionKey, ScreenRotation,
    },
};
use mgo_core::{
    Action, Controller,
    peer_ports::{PeerBridgeError, RemotePrincipalRequest},
    phase1::{
        DeviceSession, ErrorCode,
        action::{
            ActionEnvelope, ActionPayload, DispatchAcceptance, DispatchReceipt, LaunchTarget,
        },
        audit::{AuditActor, AuditEvent, HumanCredentialAuditOutcome},
        delivery::{DeliveryDisposition, EffectConfirmation},
        human::*,
        identity::*,
        result::{OperationOutcome, OperationResult, OperationState, WasDispatched},
        version::{ProtocolVersion, SchemaVersion},
    },
};
use mgo_daemon::phone_api::{
    MAX_PHONE_API_REQUEST_BYTES, PhoneApiAdmission, PhoneApiDispatcher, PhoneApiOutcome,
    PhoneApiRequest,
};
use mgo_daemon::phone_api_server::PhoneApiClock;
use mgo_daemon::{
    host_runtime::{
        audit::{AuditContext, AuditService},
        claim::{
            ClaimAuthenticationRequest, ClaimAuthenticator, ClaimAuthorityConfig,
            HostClaimAuthority,
        },
        runtime::{
            AdapterDispatch, HumanActionSubmission, InputAdapter, RuntimeConfig, SessionRuntime,
        },
        security::RemotePrincipalAuthenticator,
    },
    phone_api_server::{PhoneAudit, PhoneJournal, PhoneLedger},
};

use std::{
    fs::{File, OpenOptions},
    io::{BufReader, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{
            fs::{MetadataExt, OpenOptionsExt},
            net::UnixStream,
        },
    },
    sync::atomic::{AtomicU64, Ordering},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

mod frame;
pub(crate) mod guard;
mod phone;
mod phone_private;
pub(super) fn serve(
    serial: &str,
    transport: u64,
    adb_path: Option<&str>,
    adb_sha256: Option<&str>,
    adb_version: Option<&str>,
    http_addr: Option<&str>,
) -> Result<(), ErrorCode> {
    phone::serve(
        serial,
        transport,
        adb_path,
        adb_sha256,
        adb_version,
        http_addr,
    )
}
#[cfg(test)]
mod frame_tests;
#[cfg(test)]
mod tests;

const DENY: ErrorCode = ErrorCode::PermissionDenied;

unsafe extern "C" {
    fn getpeereid(fd: i32, uid: *mut u32, gid: *mut u32) -> i32;
    fn getsockopt(fd: i32, l: i32, n: i32, v: *mut std::ffi::c_void, z: *mut u32) -> i32;
    fn getppid() -> i32;
    fn geteuid() -> u32;
    fn getsid(pid: i32) -> i32;
    fn dup(fd: i32) -> i32;
}

struct Caller {
    stream: UnixStream,
    uid: u32,
    sid: i32,
    pid: i32,
}
impl Caller {
    fn verify(&self) -> Result<(), ErrorCode> {
        let (mut uid, mut gid, mut pid, mut len) = (0, 0, 0i32, 4u32);
        let fd = self.stream.as_raw_fd();
        // Darwin LOCAL_PEERPID and getpeereid read the peer from the accepted
        // socket, not the environment/wire. Require the invoking parent/session.
        let valid = unsafe {
            getpeereid(fd, &mut uid, &mut gid) == 0
                && getsockopt(fd, 0, 2, (&mut pid as *mut i32).cast(), &mut len) == 0
                && len == 4
                && pid > 1
                && pid == self.pid
                && pid == getppid()
                && uid != 0
                && uid == self.uid
                && uid == geteuid()
                && self.sid > 0
                && getsid(pid) == self.sid
                && self.sid == getsid(0)
        };
        if valid { Ok(()) } else { Err(DENY) }
    }
    // After dispatch authorization, EOF, additional bytes (including CANCEL),
    // or unexpected socket errors are not authority to spawn the mutation.
    fn dispatch_live(&self) -> Result<(), ErrorCode> {
        self.verify()?;
        if socket_quiet(&self.stream) {
            Ok(())
        } else {
            Err(DENY)
        }
    }
    fn uid(&self) -> OsUserId {
        OsUserId::new(format!("uid-{}", self.uid)).unwrap()
    }
    fn sid(&self) -> OsSessionId {
        OsSessionId::new(format!("sid-{}", self.sid)).unwrap()
    }
}
fn socket_quiet(socket: &UnixStream) -> bool {
    let mut b = 0u8;
    unsafe extern "C" {
        fn recv(fd: i32, p: *mut u8, n: usize, flags: i32) -> isize;
    }
    // Darwin MSG_PEEK | MSG_DONTWAIT: data, EOF and errors all veto start.
    (unsafe { recv(socket.as_raw_fd(), &mut b, 1, 0x82) } < 0)
        && std::io::Error::last_os_error().kind() == std::io::ErrorKind::WouldBlock
}
impl ClaimAuthenticator for Caller {
    fn authenticate(&self, r: ClaimAuthenticationRequest<'_>) -> Result<(), ErrorCode> {
        self.verify()?;
        if r.os_user_id == &self.uid() && r.os_session_id == &self.sid() {
            Ok(())
        } else {
            Err(DENY)
        }
    }
}
struct NoPeer;
impl RemotePrincipalAuthenticator for NoPeer {
    fn attest(&self, _: &RemotePrincipalRequest) -> Result<ActorIdentity, PeerBridgeError> {
        Err(PeerBridgeError::Internal)
    }
}

// The takeover broker mints only the scope carried by the server-created
// challenge. The stop UI arms a release-only challenge. The mirror route arms
// Tap, Swipe and Release, never LaunchApp or data-changing actions.
// Each challenge carries its own presence deadline, set when the takeover is
// requested, so service lifetime never decides whether a human may take over.
struct TakeoverBroker {
    challenge: Mutex<Option<(HumanTakeoverCredential, Instant, HumanActionScope)>>,
    #[cfg(test)]
    policy: Option<bool>,
}

/// Presence window for one takeover challenge, measured from the request.
const TAKEOVER_PRESENCE_WINDOW: std::time::Duration = std::time::Duration::from_secs(12);

impl TakeoverBroker {
    fn arm(&self, credential: HumanTakeoverCredential) -> Result<(), ErrorCode> {
        let deadline = Instant::now() + TAKEOVER_PRESENCE_WINDOW;
        let scope = credential.scope.clone();
        *self.challenge.lock().map_err(|_| DENY)? = Some((credential, deadline, scope));
        Ok(())
    }
}

impl HumanTakeoverVerifier for TakeoverBroker {
    fn verify_and_consume(
        &self,
        c: &HumanTakeoverCredential,
        e: &CredentialExpectation,
    ) -> Result<VerifiedHumanIdentity, HumanCredentialError> {
        let Some((expected, deadline, expected_scope)) = self
            .challenge
            .lock()
            .map_err(|_| HumanCredentialError::BrokerUnavailable)?
            .take()
        else {
            return Err(HumanCredentialError::Replayed);
        };
        if expected != *c {
            return Err(HumanCredentialError::Replayed);
        }
        if Instant::now() >= deadline {
            return Err(HumanCredentialError::Expired);
        }
        if c.scope != expected_scope
            || c.subject_actor_id != e.actor_id
            || c.device_id != e.device_id
            || c.session_id != e.session_id
            || c.claim_id != e.claim_id
            || c.claim_epoch != e.claim_epoch
            || c.os_user_id != e.os_user_id
            || c.os_session_id != e.os_session_id
            || e.now < c.issued_at
            || e.now >= c.expires_at
        {
            return Err(HumanCredentialError::WrongScope);
        }
        presence(
            c"Stop the queued AI launch and take control without launching any app.",
            #[cfg(test)]
            self.policy,
        )
        .map_err(|e| {
            if e == ErrorCode::BrokerUnavailable {
                HumanCredentialError::BrokerUnavailable
            } else {
                HumanCredentialError::Invalid
            }
        })?;
        if Instant::now() >= deadline {
            return Err(HumanCredentialError::Expired);
        }
        Ok(VerifiedHumanIdentity {
            actor_id: e.actor_id.clone(),
            credential_id: c.credential_id.clone(),
            actor_class: ActorClass::HumanBrokerVerified,
        })
    }
}

fn presence(reason: &std::ffi::CStr, #[cfg(test)] decision: Option<bool>) -> Result<(), ErrorCode> {
    #[cfg(test)]
    let accepted = {
        let _ = reason;
        decision.ok_or(ErrorCode::BrokerUnavailable)?
    };
    #[cfg(not(test))]
    let accepted = {
        unsafe extern "C" {
            fn mgo_confirm_launch(reason: *const std::ffi::c_char) -> i32;
        }
        match unsafe { mgo_confirm_launch(reason.as_ptr()) } {
            1 => true,
            0 => false,
            _ => return Err(ErrorCode::BrokerUnavailable),
        }
    };
    if accepted { Ok(()) } else { Err(DENY) }
}
struct Consent {
    approved: ActionEnvelope,
    until: Instant,
}
impl Consent {
    fn obtain(
        envelope: &ActionEnvelope,
        caller: &Caller,
        serial: &str,
        transport: u64,
        until: Instant,
        #[cfg(test)] policy: Option<bool>,
    ) -> Result<Self, ErrorCode> {
        caller.verify()?;
        if Instant::now() >= until
            || envelope.actor.actor_class != ActorClass::AiOrUntrustedSameUser
        {
            return Err(DENY);
        }
        let ActionPayload::LaunchApp {
            target: LaunchTarget::ConnectedPhone { device_id, package },
        } = &envelope.action
        else {
            return Err(DENY);
        };
        if device_id != &envelope.device_id {
            return Err(DENY);
        }
        let reason=std::ffi::CString::new(format!("Allow local AI process {} to request one launch of {} on USB phone {} (transport {}) within 12 seconds.",caller.pid,package.as_str(),serial,transport)).map_err(|_|DENY)?;
        presence(
            &reason,
            #[cfg(test)]
            policy,
        )?;
        caller.verify()?;
        if Instant::now() >= until {
            return Err(ErrorCode::DeadlineExceeded);
        }
        Ok(Self {
            approved: envelope.clone(),
            until,
        })
    }
    fn permits(&self, envelope: &ActionEnvelope) -> bool {
        Instant::now() < self.until && self.approved == *envelope
    }
}
struct Pending {
    usb: UsbLaunch,
    consent: Consent,
    monitor: UnixStream,
}
/// An in-memory FrameReady projection for the selected USB session. Pixel bytes
/// remain owned by the returned value and are never journaled, audited, or
/// serialized by the daemon.
#[derive(Debug)]
pub(super) struct FrameReady {
    pub key: FrameSubscriptionKey,
    pub token: FrameDeliveryToken,
    pub metadata: FrameMetadata,
    pub frame: AndroidFrame,
}

pub(super) struct FrameProvider {
    source: UsbLaunch,
    key: FrameSubscriptionKey,
    surface_token_id: SurfaceTokenId,
    sequence: AtomicU64,
    transform_generation: TransformGeneration,
    gate: Arc<frame::FrameGenerationGate>,
}

impl FrameProvider {
    fn new(source: UsbLaunch, session: &DeviceSession) -> Result<Self, ErrorCode> {
        Ok(Self {
            source,
            key: FrameSubscriptionKey {
                device_id: session.device_id.clone(),
                session_id: session.session_id.clone(),
                stream_id: StreamId::new(format!(
                    "usb-stream-{}",
                    session.session_generation.get()
                ))?,
                subscription_id: SubscriptionId::new(format!(
                    "usb-sub-{}",
                    session.session_generation.get()
                ))?,
            },
            surface_token_id: SurfaceTokenId::new(format!(
                "usb-surface-{}",
                session.session_generation.get()
            ))?,
            sequence: AtomicU64::new(1),
            transform_generation: TransformGeneration::new(1),
            gate: Arc::new(frame::FrameGenerationGate::new()),
        })
    }

    pub(super) fn key(&self) -> &FrameSubscriptionKey {
        &self.key
    }

    pub(super) fn gate(&self) -> &frame::FrameGenerationGate {
        &self.gate
    }

    /// Capture one frame only while the caller presents the exact session key.
    /// A caller cannot select another device/session by changing display data.
    pub(super) fn next(
        &self,
        key: &FrameSubscriptionKey,
        deadline: Instant,
    ) -> Result<FrameReady, ErrorCode> {
        if key != &self.key {
            return Err(ErrorCode::StaleSession);
        }
        let mut frame = self
            .source
            .capture_frame(deadline)
            .map_err(map_android_error)?;
        let sequence = self.sequence.fetch_add(1, Ordering::SeqCst);
        frame.sequence = sequence;
        let observed_at = TimestampMs(frame.captured_at_ms);
        let transform = DisplayTransform {
            generation: self.transform_generation,
            rotation: ScreenRotation::Degrees0,
            device_width: frame.width,
            device_height: frame.height,
            viewport_width: frame.width,
            viewport_height: frame.height,
            offset_x: 0,
            offset_y: 0,
        };
        let metadata = FrameMetadata {
            sequence,
            capture_clock_id: BootId::new("usb-capture-clock")?,
            captured_at: MonotonicMillis(frame.captured_at_ms),
            width: frame.width,
            height: frame.height,
            pixel_format: "opaque".into(),
            codec_format: frame.encoding.clone(),
            orientation: ScreenRotation::Degrees0,
            display_transform: transform,
            keyframe: true,
            discontinuity: false,
            byte_len: frame.bytes.len() as u64,
            evidence: EvidenceReference {
                evidence_id: EvidenceId::new(format!("usb-frame-{sequence}"))?,
                kind: EvidenceKind::HostIntegration,
                source: "authorized-usb-session".into(),
                source_version: "1".into(),
                observed_at,
                hash: Sha256::from_bytes(mgo_daemon::host_runtime::claim::sha256(&frame.bytes)),
                interpretation: "in-memory frame metadata; bytes are not retained".into(),
            },
        };
        self.gate.publish(&self.key, &metadata);
        let token = FrameDeliveryToken {
            key: self.key.clone(),
            sequence,
            credit_generation: 1,
            byte_len: metadata.byte_len,
            surface_token_id: self.surface_token_id.clone(),
            expires_at: TimestampMs(observed_at.0.saturating_add(5_000)),
        };
        Ok(FrameReady {
            key: self.key.clone(),
            token,
            metadata,
            frame,
        })
    }
}

struct Adapter {
    operation: Mutex<()>,
    pending: Mutex<Option<Pending>>,
    human_source: Mutex<Option<UsbLaunch>>,
    frame_provider: Mutex<Option<FrameProvider>>,
    adb_path: Mutex<Option<String>>,
    serial: String,
    transport_id: u64,
    active_grant: Mutex<Option<GrantId>>,
    frame_authorization: Mutex<Option<(OperationId, frame::FrameGeneration)>>,
    device: DeviceId,
    binding: Mutex<Option<(SessionId, ClaimId, ClaimEpoch, FenceEpoch)>>,
    caller: Arc<Caller>,
}
impl Adapter {
    fn dispatch_launch_app(
        &self,
        e: &ActionEnvelope,
        at: TimestampMs,
    ) -> Result<AdapterDispatch, ErrorCode> {
        self.caller.verify()?;
        let b = self.binding.lock().map_err(|_| DENY)?;
        if self.device != e.device_id
            || b.as_ref()
                != Some(&(
                    e.session_id.clone(),
                    e.claim_id.clone(),
                    e.claim_epoch,
                    e.fence_epoch,
                ))
        {
            return Err(DENY);
        }
        let ActionPayload::LaunchApp {
            target: LaunchTarget::ConnectedPhone { device_id, package },
        } = &e.action
        else {
            return Err(DENY);
        };
        if device_id != &self.device {
            return Err(DENY);
        }
        let pending = self.pending.lock().map_err(|_| DENY)?.take().ok_or(DENY)?;
        let human_source = pending.usb.clone();
        if !pending.consent.permits(e) {
            return Err(DENY);
        }
        pending
            .usb
            .start_once(package, pending.consent.until, || {
                self.caller.dispatch_live().is_ok()
                    && socket_quiet(&pending.monitor)
                    && pending.consent.permits(e)
            })
            .map_err(|_| ErrorCode::OutcomeUnknown)?;
        *self.human_source.lock().map_err(|_| DENY)? = Some(human_source);
        Ok(AdapterDispatch {
            receipt: DispatchReceipt {
                acceptance: DispatchAcceptance::Accepted,
                observed_at: at,
                accepted_at: Some(at),
                evidence: None,
            },
            result: OperationResult {
                schema_version: SchemaVersion::RESULT_V1,
                operation_id: e.operation_id.clone(),
                device_id: e.device_id.clone(),
                session_id: e.session_id.clone(),
                claim_id: e.claim_id.clone(),
                claim_epoch: e.claim_epoch,
                fence_epoch: e.fence_epoch,
                actor_id: e.actor.actor_id.clone(),
                state: OperationState::Completed,
                outcome: OperationOutcome::Completed,
                was_dispatched: WasDispatched::True,
                effect_confirmation: EffectConfirmation::NotRequested,
                delivery_disposition: DeliveryDisposition::DeliveredUnverified,
                lease_invalidated: false,
                error: None,
                evidence: None,
                accepted_at: at,
                dispatched_at: Some(at),
                finished_at: Some(at),
                reconciled_at: None,
            },
        })
    }
}
/// Convert a validated human action into the bounded device-domain ADB input
/// set. No shell fragment, executable, or host pointer path is reachable.
fn to_usb_action(action: &ActionPayload) -> Result<Action, ErrorCode> {
    match action {
        ActionPayload::Tap { x, y } => Ok(Action::Tap { x: *x, y: *y }),
        ActionPayload::Swipe { x1, y1, x2, y2 } => Ok(Action::Swipe {
            x1: *x1,
            y1: *y1,
            x2: *x2,
            y2: *y2,
        }),
        ActionPayload::InputText { text } => Ok(Action::InputText {
            text: text.expose_to_authenticated_adapter().to_owned(),
        }),
        ActionPayload::PressKey { key } => Ok(Action::PressKey {
            key: key.expose_to_authenticated_adapter().to_owned(),
        }),
        ActionPayload::UiReference { .. } | ActionPayload::LaunchApp { .. } => {
            Err(ErrorCode::UnsupportedCapability)
        }
    }
}

fn map_android_error(error: AndroidError) -> ErrorCode {
    match error {
        AndroidError::InvalidData | AndroidError::InvalidRequest => ErrorCode::InvalidRequest,
        AndroidError::TransportDisconnected | AndroidError::AdbUnavailable => {
            ErrorCode::BackendDisconnected
        }
        AndroidError::Timeout => ErrorCode::BackendTimeout,
        AndroidError::BackendFailed => ErrorCode::BackendError,
        AndroidError::FrameTooLarge | AndroidError::UiTreeTooLarge => ErrorCode::InvalidRequest,
        _ => ErrorCode::BackendError,
    }
}

impl InputAdapter for Adapter {
    fn supports_launch(&self) -> bool {
        true
    }
    fn bind_session(&self, s: &DeviceSession) -> Result<(), ErrorCode> {
        let mut b = self.binding.lock().map_err(|_| DENY)?;
        if s.device_id != self.device || b.is_some() {
            return Err(DENY);
        }
        *b = Some((
            s.session_id.clone(),
            s.claim_id.clone(),
            s.claim_epoch,
            s.fence_epoch,
        ));
        Ok(())
    }
    fn cancel_and_confirm(
        &self,
        d: &DeviceId,
        s: &SessionId,
        f: FenceEpoch,
    ) -> Result<(), ErrorCode> {
        let mut b = self.binding.lock().map_err(|_| DENY)?;
        let (sid, _, _, old) = b.as_mut().ok_or(DENY)?;
        if d != &self.device || s != sid || old.get().checked_add(1) != Some(f.get()) {
            return Err(DENY);
        }
        *old = f;
        Ok(())
    }
    fn dispatch_human(
        &self,
        session: &DeviceSession,
        submission: &HumanActionSubmission,
        at: TimestampMs,
    ) -> Result<AdapterDispatch, ErrorCode> {
        // SessionRuntime has already atomically verified claim, fence and grant;
        // repeat the complete device/session/claim/fence tuple under the same
        // adapter operation lock immediately before delivery.
        let _operation = self.operation.lock().map_err(|_| DENY)?;
        self.caller.verify()?;
        // The binding guard must be released before delivery: the delivery
        // closure re-reads the same binding to fail closed on a fence change,
        // and a non-reentrant mutex cannot be taken twice by one thread.
        let (bound_session, bound_claim, bound_claim_epoch, bound_fence) = {
            let binding = self.binding.lock().map_err(|_| DENY)?;
            let (session, claim, claim_epoch, fence) = binding.as_ref().ok_or(DENY)?;
            (session.clone(), claim.clone(), *claim_epoch, *fence)
        };
        if self.device != session.device_id
            || bound_session != session.session_id
            || bound_claim != session.claim_id
            || bound_claim_epoch != session.claim_epoch
            || bound_fence != session.fence_epoch
            || submission.request.expected_fence_epoch != session.fence_epoch
        {
            return Err(DENY);
        }
        if let Some((operation_id, generation)) =
            self.frame_authorization.lock().map_err(|_| DENY)?.take()
        {
            if operation_id != submission.operation_id {
                return Err(DENY);
            }
            let provider_guard = self.frame_provider.lock().map_err(|_| DENY)?;
            let provider = provider_guard.as_ref().ok_or(DENY)?;
            provider
                .gate()
                .check(
                    &generation.key,
                    generation.sequence,
                    generation.credit_generation,
                    generation.transform_generation,
                )
                .map_err(|_| DENY)?;
        }
        // Take the source out of the lock before any branch, and never hold a
        // `human_source` or `frame_provider` guard across `dispatch_input`:
        // the delivery closure re-reads shared state on the same thread.
        let existing_source = self.human_source.lock().map_err(|_| DENY)?.clone();
        let source = match existing_source {
            Some(source) => source,
            None => {
                // A mirror takeover can begin from a frame-only session. Reuse the
                // exact source that produced the frame after all runtime checks have
                // passed, without requiring an earlier AI launch dispatch.
                let source = {
                    let provider_guard = self.frame_provider.lock().map_err(|_| DENY)?;
                    let provider = provider_guard.as_ref().ok_or(DENY)?;
                    provider.source.clone()
                };
                *self.human_source.lock().map_err(|_| DENY)? = Some(source.clone());
                source
            }
        };
        let action = to_usb_action(&submission.request.action)?;
        source
            .dispatch_input(&action, Instant::now() + Duration::from_secs(5), || {
                self.caller.verify().is_ok()
                    && self
                        .binding
                        .lock()
                        .ok()
                        .and_then(|binding| binding.clone())
                        .is_some_and(|(_, _, _, fence)| fence == session.fence_epoch)
            })
            .map_err(map_android_error)?;
        Ok(AdapterDispatch {
            receipt: DispatchReceipt {
                acceptance: DispatchAcceptance::Accepted,
                observed_at: at,
                accepted_at: Some(at),
                evidence: None,
            },
            result: OperationResult {
                schema_version: SchemaVersion::RESULT_V1,
                operation_id: submission.operation_id.clone(),
                device_id: session.device_id.clone(),
                session_id: session.session_id.clone(),
                claim_id: session.claim_id.clone(),
                claim_epoch: session.claim_epoch,
                fence_epoch: session.fence_epoch,
                actor_id: submission.request.actor.actor_id.clone(),
                state: OperationState::Completed,
                outcome: OperationOutcome::Completed,
                was_dispatched: WasDispatched::True,
                effect_confirmation: EffectConfirmation::NotRequested,
                delivery_disposition: DeliveryDisposition::DeliveredUnverified,
                lease_invalidated: false,
                error: None,
                evidence: None,
                accepted_at: at,
                dispatched_at: Some(at),
                finished_at: Some(at),
                reconciled_at: None,
            },
        })
    }
    fn dispatch_launch(
        &self,
        e: &ActionEnvelope,
        at: TimestampMs,
    ) -> Result<AdapterDispatch, ErrorCode> {
        self.dispatch_launch_app(e, at)
    }
    fn dispatch(&self, _: &ActionEnvelope, _: TimestampMs) -> Result<AdapterDispatch, ErrorCode> {
        Err(ErrorCode::UnsupportedCapability)
    }
}
fn host_lock() -> Result<File, ErrorCode> {
    // One fixed machine-wide inode under the sticky system temp directory. No
    // unlink on exit (which would split the lock). Another owner's inode denies.
    #[cfg(not(test))]
    let lock_path = std::path::Path::new("/private/tmp/mgo-usb-launch-v1.lock").to_path_buf();
    #[cfg(test)]
    let lock_path =
        std::env::temp_dir().join(format!("mgo-launch-test-lock-{}", std::process::id()));
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(0x100 /* Darwin O_NOFOLLOW */)
        .open(lock_path)
        .map_err(|_| ErrorCode::OwnershipUncertain)?;
    let meta = file.metadata().map_err(|_| DENY)?;
    if !meta.is_file()
        || meta.nlink() != 1
        || meta.uid() != unsafe { geteuid() }
        || meta.mode() & 0o077 != 0
    {
        return Err(DENY);
    }
    file.try_lock().map_err(|_| ErrorCode::OwnershipUncertain)?;
    Ok(file)
}

fn operation() -> Result<OperationId, ErrorCode> {
    let mut b = [0; 16];
    File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut b))
        .map_err(|_| DENY)?;
    let hex = b.iter().map(|x| format!("{x:02x}")).collect::<String>();
    OperationId::new(format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    ))
    .map_err(Into::into)
}

// The real lane does not inherit PATH, HOME, SDK paths or MGO_ADB_PATH as
// executable authority. A system administrator must provision platform-tools
// here; every ancestor and the binary must be root-owned and not writable by
// group/other. Do not silently use a different program if it is absent.
//
// An explicitly configured development/test path is accepted only when the
// operator pinned its digest and vendor version and the operator owns the
// binary and every ancestor, with no group- or world-writable directory in the
// chain. That path is never a fallback for the fixed system identity.
#[cfg(not(test))]
fn trusted_adb(
    configured_path: Option<&str>,
    configured_sha256: Option<&str>,
    configured_version: Option<&str>,
) -> Result<String, ErrorCode> {
    use mgo_backend_android::transport::trust::verify_configured_adb;
    let configured = match (configured_path, configured_sha256, configured_version) {
        (Some(path), Some(digest), Some(version)) => Some((path, digest, version)),
        (None, None, None) => None,
        _ => return Err(ErrorCode::InvalidRequest),
    };
    if let Some((path, digest, version)) = configured {
        // The explicitly configured binary is the only executable authority for
        // this invocation. It is accepted only after the owner, mode, ancestry,
        // digest and vendor-version checks pass. There is no PATH fallback, no
        // implicit SDK lookup, and no fallback to another binary when it fails.
        let verified =
            verify_configured_adb(path, digest, version, unsafe { geteuid() }).map_err(|_| DENY)?;
        return Ok(verified.path.to_string_lossy().into_owned());
    }
    let path = std::path::Path::new("/Library/Android/sdk/platform-tools/adb");
    for item in path.ancestors() {
        let m = item
            .symlink_metadata()
            .map_err(|_| ErrorCode::BackendDisconnected)?;
        if m.uid() != 0
            || m.mode() & 0o022 != 0
            || if item == path {
                !m.is_file() || m.mode() & 0o111 == 0
            } else {
                !m.is_dir()
            }
        {
            return Err(DENY);
        }
    }
    Ok(path.to_string_lossy().into_owned())
}
