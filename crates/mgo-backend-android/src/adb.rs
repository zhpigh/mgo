//! Real ADB adapter. It is implemented but deliberately not real-device verified.

use crate::{
    ActionCounters, AndroidError,
    device::{
        AndroidAdapter, AndroidCapability, AndroidCapabilityRecord, AndroidConnectRequest,
        AndroidDeviceDescriptor, AndroidFrame, AndroidTransport, AndroidUiTree, CapabilityState,
        PowerCommand, WindowCommand,
    },
    human::{HumanGrantRegistry, HumanTakeoverAuthority},
    transport::AdbTransport,
};
use mgo_core::{
    Action, Backend, BackendStatus, ControlError,
    phase1::{human::HumanTakeoverRequest, identity::GrantId},
};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

#[derive(Default, Clone, Copy)]
struct AdbCounters {
    actions: ActionCounters,
    real_transport_calls: u64,
}

pub struct AdbAndroidBackend {
    transport: Arc<AdbTransport>,
    human: Option<Arc<HumanGrantRegistry>>,
    counters: Mutex<AdbCounters>,
}

impl AdbAndroidBackend {
    pub fn new(
        adb_path: impl Into<String>,
        verifier: Option<Arc<dyn mgo_core::phase1::human::HumanTakeoverVerifier>>,
    ) -> Self {
        Self {
            transport: Arc::new(AdbTransport::new(adb_path)),
            human: verifier.map(|verifier| Arc::new(HumanGrantRegistry::new(verifier))),
            counters: Mutex::default(),
        }
    }

    fn counted<T>(
        &self,
        call: impl FnOnce() -> Result<T, AndroidError>,
    ) -> Result<T, AndroidError> {
        self.counters.lock().unwrap().real_transport_calls += 1;
        call()
    }

    fn execute_input(&self, action: &Action, timeout: Duration) -> Result<(), AndroidError> {
        // An action in flight is already an attempt, but not yet a success.
        {
            let mut counters = self.counters.lock().unwrap();
            counters.actions.attempts += 1;
            counters.real_transport_calls += 1;
        }
        self.transport.execute_device_input(action, timeout)?;
        self.counters.lock().unwrap().actions.record_success(action);
        Ok(())
    }
}

impl Backend for AdbAndroidBackend {
    fn capabilities(&self) -> Vec<mgo_core::Capability> {
        vec![
            mgo_core::Capability::ScreenStream,
            mgo_core::Capability::UiTree,
            mgo_core::Capability::Touch,
            mgo_core::Capability::TextInput,
            mgo_core::Capability::KeyInput,
        ]
    }

    fn status(&self) -> BackendStatus {
        // `real_device` reflects the presence of a connected ADB target; it
        // does not exclude emulator serials. A discovered but unauthorized
        // device has no connected serial and stays offline until authorized
        // and connected. `input_reached_device` is cumulative transport-boundary
        // success, not confirmation of remote shell success or a UI effect.
        // Connection state is independent of the counters. Read it before
        // locking them so the transport lock, lookup and clone cannot delay
        // counter updates.
        let connected = self.transport.connected_device_id();
        let counters = *self.counters.lock().unwrap();
        let action_calls = counters.actions.executed;
        #[cfg(test)]
        crate::tests::after_success_count_sampled();
        BackendStatus {
            name: "android-adb".into(),
            transport: "adb".into(),
            mock: false,
            real_device: connected.is_some(),
            online: connected.is_some(),
            action_calls,
            action_attempts: counters.actions.attempts,
            real_transport_calls: counters.real_transport_calls,
            last_action: counters.actions.last.map(str::to_owned),
            input_reached_device: counters.actions.executed != 0,
        }
    }

    fn execute(&self, action: &Action, timeout: Duration) -> Result<(), ControlError> {
        self.execute_input(action, timeout)
            .map_err(ControlError::from)
    }

    fn cancel(&self) {
        // ADB input commands are bounded child processes. Cancellation is
        // cooperative at the transport deadline and never host-input based.
    }

    fn reconnect(&self) -> Result<(), ControlError> {
        self.counted(|| self.transport.reconnect(Duration::from_secs(5)))
            .map(|_| ())
            .map_err(ControlError::from)
    }
}

impl AndroidAdapter for AdbAndroidBackend {
    fn connected_device_id(&self) -> Option<String> {
        self.transport.connected_device_id()
    }

    fn capability_matrix(&self) -> Vec<AndroidCapabilityRecord> {
        use AndroidCapability::*;
        [
            Discovery,
            VideoObservation,
            UiTree,
            Touch,
            KeyInput,
            TextInput,
            PowerControl,
            WindowControl,
            HumanTakeover,
        ]
        .into_iter()
        .map(|capability| AndroidCapabilityRecord {
            capability,
            state: CapabilityState::NotRealDeviceVerified,
            evidence: "public-adb-behavior",
            reason: "Implemented against public ADB behavior; no hardware validation performed.",
        })
        .chain(std::iter::once(AndroidCapabilityRecord {
            capability: ClipboardRead,
            state: CapabilityState::Blocked,
            evidence: "android-clipboard-restrictions",
            reason: "Shell clipboard access is version/permission dependent; fail closed.",
        }))
        .chain(std::iter::once(AndroidCapabilityRecord {
            capability: ClipboardWrite,
            state: CapabilityState::Blocked,
            evidence: "android-clipboard-restrictions",
            reason: "Shell clipboard access is version/permission dependent; fail closed.",
        }))
        .collect()
    }

    fn discover_devices(&self) -> Result<Vec<AndroidDeviceDescriptor>, AndroidError> {
        self.counted(|| self.transport.discover(Duration::from_secs(5)))
    }

    fn connect_device(
        &self,
        request: &AndroidConnectRequest,
        timeout: Duration,
    ) -> Result<AndroidDeviceDescriptor, AndroidError> {
        self.counted(|| self.transport.connect(request, timeout))
    }

    fn pair_device(
        &self,
        endpoint: &str,
        pairing_code: &str,
        timeout: Duration,
    ) -> Result<(), AndroidError> {
        self.counted(|| self.transport.pair(endpoint, pairing_code, timeout))
    }

    fn observe_frame(&self, timeout: Duration) -> Result<AndroidFrame, AndroidError> {
        self.counted(|| self.transport.capture_frame(timeout))
    }

    fn snapshot_ui_tree(&self, timeout: Duration) -> Result<AndroidUiTree, AndroidError> {
        self.counted(|| self.transport.snapshot_ui_tree(timeout))
    }

    fn clipboard_get(&self, _: Duration) -> Result<Option<String>, AndroidError> {
        Err(AndroidError::Unsupported)
    }

    fn clipboard_set(&self, _: &str, _: Duration) -> Result<(), AndroidError> {
        Err(AndroidError::Unsupported)
    }

    fn power(&self, command: PowerCommand, timeout: Duration) -> Result<(), AndroidError> {
        let key = match command {
            PowerCommand::Toggle => "26",
            PowerCommand::ScreenOn => "224",
            PowerCommand::ScreenOff => "223",
        };
        let action = Action::PressKey { key: key.into() };
        self.execute_input(&action, timeout)
    }

    fn window(&self, command: WindowCommand, timeout: Duration) -> Result<(), AndroidError> {
        let key = match command {
            WindowCommand::Home => "3",
            WindowCommand::Back => "4",
            WindowCommand::Recents => "187",
        };
        let action = Action::PressKey { key: key.into() };
        self.execute_input(&action, timeout)
    }

    fn shutdown(&self) -> Result<(), AndroidError> {
        self.counted(|| self.transport.shutdown())
    }
}

impl HumanTakeoverAuthority for AdbAndroidBackend {
    fn takeover(
        &self,
        request: &HumanTakeoverRequest,
        context: &crate::human::HumanTakeoverContext,
    ) -> Result<crate::human::HumanGrantView, AndroidError> {
        self.human
            .as_ref()
            .ok_or(AndroidError::BrokerUnavailable)?
            .takeover(request, context)
    }

    fn validate_grant(
        &self,
        grant_id: &GrantId,
        device_id: &str,
        session_id: &str,
        fence_epoch: u64,
        now_ms: u64,
    ) -> Result<mgo_core::phase1::human::HumanActionGrant, AndroidError> {
        self.human
            .as_ref()
            .ok_or(AndroidError::BrokerUnavailable)?
            .validate_grant(grant_id, device_id, session_id, fence_epoch, now_ms)
    }

    fn release_grant(&self, grant_id: &GrantId) -> Result<(), AndroidError> {
        self.human
            .as_ref()
            .ok_or(AndroidError::BrokerUnavailable)?
            .release_grant(grant_id)
    }

    fn grant(&self, grant_id: &GrantId) -> Option<mgo_core::phase1::human::HumanActionGrant> {
        self.human.as_ref()?.grant(grant_id)
    }

    fn active_grants(&self) -> Vec<mgo_core::phase1::human::HumanActionGrant> {
        self.human
            .as_ref()
            .map(|human| human.active_grants())
            .unwrap_or_default()
    }

    fn revoke_grants(
        &self,
    ) -> Result<Vec<mgo_core::phase1::human::HumanActionGrant>, AndroidError> {
        match &self.human {
            Some(human) => human.revoke_grants(),
            None => Ok(Vec::new()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use crate::device::{AndroidAdapter, TransportKind, TrustState};
    #[cfg(unix)]
    use crate::transport::ANDROID_PROTOCOL_VERSION;

    #[test]
    fn adb_status_leaves_counters_unlocked_during_transport_lookup() {
        use std::{cell::Cell, rc::Rc};

        let backend = Arc::new(AdbAndroidBackend::new("unused-adb", None));
        let counters_available = Rc::new(Cell::new(None));
        let probe_result = Rc::clone(&counters_available);
        let probe_backend = Arc::clone(&backend);
        AdbTransport::on_next_connected_device_id(move || {
            // Observe the counter lock from inside the transport lookup. A
            // single nonblocking attempt gives us the lock state at this point.
            probe_result.set(Some(probe_backend.counters.try_lock().is_ok()));
        });

        backend.status();
        assert_eq!(
            counters_available.get(),
            Some(true),
            "status must leave the counters unlocked during the transport lookup"
        );
    }

    /// The file name of the fake `adb` hold gate inside a fixture directory.
    ///
    /// The gate is a named pipe: the fake `adb` blocks on a read of it while it
    /// holds a device input. A named pipe read sleeps in the kernel, so a
    /// holding fake `adb` spends no CPU and forks no processes. The busy-wait
    /// it replaces (`while [ -e ... ]; do sleep 0.01; done`) forked a fresh
    /// `/bin/sleep` about a hundred times a second for the whole hold.
    #[cfg(unix)]
    const INPUT_GATE_FILE: &str = "input-gate";

    /// The file name of the marker that requests that the fake `adb` hold a
    /// device input until the gate is released.
    #[cfg(unix)]
    const HOLD_INPUT_FILE: &str = "hold-input";

    /// The file name of the marker that records that the fake `adb` reached
    /// the held input.
    #[cfg(unix)]
    const INPUT_STARTED_FILE: &str = "input-started";

    /// The file name of the per-fixture device listing the fake `adb` serves.
    #[cfg(unix)]
    const DEVICES_FILE: &str = "devices.txt";

    /// The file name of the per-fixture marker the fake `adb` appends to.
    #[cfg(unix)]
    const INVOKED_FILE: &str = "invoked";

    /// The file name of the fake `adb` executable inside a fixture directory.
    #[cfg(unix)]
    const ADB_FILE: &str = "adb";

    /// The shared fake `adb` script, written and executed at most once per
    /// test process.
    ///
    /// macOS charges a one-time validation cost when a newly written
    /// executable is first executed: measured here at roughly 130 ms to
    /// 810 ms, against a one-second budget, and it lands on whichever
    /// command happens to run first. Every fixture used to write its own
    /// script, so every test paid that cost on its own first
    /// `adb devices -l` -- the call inside `connect_device` -- and under a
    /// parallel run that cost sometimes exceeded the budget and turned into a
    /// `Timeout`. Writing the script once and pointing every fixture at it
    /// through a symlink pays the cost once per process instead of once per
    /// test, and the symlink is resolved by the kernel without re-validating
    /// the target.
    #[cfg(unix)]
    fn shared_fake_adb_script() -> &'static std::path::Path {
        use std::sync::OnceLock;
        static SCRIPT: OnceLock<std::path::PathBuf> = OnceLock::new();
        SCRIPT.get_or_init(|| {
            use std::io::Write;
            use std::os::unix::fs::PermissionsExt;
            let directory = std::env::temp_dir().join(format!(
                "mgo-fake-adb-shared-{}",
                std::process::id()
            ));
            std::fs::create_dir_all(&directory).unwrap();
            let script = directory.join(ADB_FILE);
            // The script is generic: each fixture supplies its own
            // device listing, marker and hold gate, and the script finds
            // them next to its own invocation path.
            let mut file = std::fs::File::create(&script).unwrap();
            writeln!(file, "#!/bin/sh").unwrap();
            writeln!(
                file,
                "printf 'invoked\\n' >> \"${{0%/*}}/{INVOKED_FILE}\""
            )
            .unwrap();
            writeln!(file, "case \"$*\" in").unwrap();
            writeln!(
                file,
                "  *\"devices -l\"*) cat \"${{0%/*}}/{DEVICES_FILE}\" ;;"
            )
            .unwrap();
            writeln!(
                file,
                "  *\"getprop ro.build.version.sdk\"*) printf '34\\n' ;;"
            )
            .unwrap();
            writeln!(file, "  *\"shell input \"*)").unwrap();
            // Open the hold gate before announcing that the input started.
            // The gate exists only in fixtures that ask for a hold, so the
            // open is conditional. Opening it first also means the gate is
            // already open when the test observes the marker and releases
            // it, so the release cannot race ahead of this open and be lost.
            writeln!(
                file,
                "    if [ -p \"${{0%/*}}/{INPUT_GATE_FILE}\" ]; then exec 3<> \"${{0%/*}}/{INPUT_GATE_FILE}\"; fi"
            )
            .unwrap();
            writeln!(file, "    : > \"${{0%/*}}/{INPUT_STARTED_FILE}\"").unwrap();
            writeln!(
                file,
                "    if [ -e \"${{0%/*}}/{HOLD_INPUT_FILE}\" ] && [ -p \"${{0%/*}}/{INPUT_GATE_FILE}\" ]; then IFS= read -r release <&3; fi"
            )
            .unwrap();
            writeln!(file, "    printf 'ok\\n' ;;").unwrap();
            writeln!(file, "  *) : ;;").unwrap();
            writeln!(file, "esac").unwrap();
            drop(file);
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
            // Pay the one-time validation cost here, while the shared script
            // is being installed, instead of inside a test's timeout budget.
            // `OnceLock` also serialises this: the first caller initialises
            // and warms the script, and every other caller blocks until that
            // is done, so no test ever starts a timer against an unvalidated
            // script.
            let warmup = std::process::Command::new(&script)
                .status()
                .expect("the shared fake adb must be executable");
            assert!(warmup.success(), "the shared fake adb must run");
            script
        })
        .as_path()
    }

    /// Point a fixture directory at the shared fake `adb` script.
    ///
    /// The symlink keeps the per-fixture behaviour: the script resolves the
    /// device listing, marker and hold gate from `${0%/*}`, which is the
    /// directory the symlink itself lives in, not the shared script's own
    /// directory.
    #[cfg(unix)]
    fn link_shared_fake_adb(directory: &std::path::Path) -> std::path::PathBuf {
        let script = directory.join(ADB_FILE);
        std::os::unix::fs::symlink(shared_fake_adb_script(), &script)
            .expect("linking the shared fake adb must succeed");
        script
    }

    /// The path of the named pipe the fake `adb` holds on.
    #[cfg(unix)]
    fn input_gate(directory: &std::path::Path) -> std::path::PathBuf {
        directory.join(INPUT_GATE_FILE)
    }

    /// Create the named pipe the fake `adb` holds on.
    ///
    /// `mkfifo` is POSIX and is only used to build a test fixture. The real
    /// ADB path never creates a pipe and never waits on one.
    #[cfg(unix)]
    fn create_input_gate(directory: &std::path::Path) -> std::path::PathBuf {
        let gate = input_gate(directory);
        let status = std::process::Command::new("mkfifo")
            .arg(&gate)
            .status()
            .expect("mkfifo must be available to build the fake adb hold gate");
        assert!(status.success(), "mkfifo failed for {}", gate.display());
        gate
    }

    /// Release the fake `adb` that is holding a device input.
    ///
    /// The gate is opened read/write, exactly as the fake `adb` opens it. A
    /// read/write open never blocks, so this release can neither stall on an
    /// absent reader nor depend on the fake `adb` still being alive. The gate
    /// path is passed as a positional argument and never interpolated into the
    /// script text, so a temp directory that contains spaces or shell
    /// metacharacters stays inert.
    #[cfg(unix)]
    fn release_held_input(directory: &std::path::Path) {
        let gate = input_gate(directory);
        let status = std::process::Command::new("sh")
            .arg("-c")
            .arg("exec 3<> \"$1\"; printf 'release\\n' >&3")
            .arg("release-held-input")
            .arg(&gate)
            .status()
            .expect("sh must be available to release the fake adb hold gate");
        assert!(status.success(), "releasing the fake adb hold gate failed");
    }

    /// Build a unique fixture directory name for this process.
    ///
    /// The fixture directory used to be named after the wall clock alone, but
    /// the clock does not have nanosecond resolution: on this host
    /// `SystemTime::now()` yielded only 130 distinct nanosecond values across
    /// 1600 samples taken from concurrent threads. Two fixtures created
    /// concurrently could therefore land in the same directory. That was
    /// survivable while each fixture wrote its own script, because
    /// `File::create` truncates an existing file, but it is fatal for a
    /// symlink: the second `symlink` call fails with `AlreadyExists` and the
    /// test panics. The counter makes the name unique within the process, and
    /// the process id keeps it unique across processes.
    #[cfg(unix)]
    fn unique_fixture_name(prefix: &str) -> String {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQUENCE: AtomicU64 = AtomicU64::new(0);
        let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
        format!("{prefix}-{}-{sequence}", std::process::id())
    }

    /// Write a deterministic fake `adb` under a test-owned temp directory.
    ///
    /// The backend owns a concrete `AdbTransport`, so injecting a mock
    /// transport would bypass the real spawn/classify path. A fake executable
    /// exercises the real `AdbTransport` and `run_command` code without adb
    /// being installed and without touching a physical device. The marker shows
    /// whether the real transport path actually ran.
    #[cfg(unix)]
    fn fake_adb(
        devices_output: &str,
    ) -> (std::path::PathBuf, std::path::PathBuf, std::path::PathBuf) {
        let unique = unique_fixture_name("mgo-adb-test");
        let directory = std::env::temp_dir().join(unique);
        std::fs::create_dir_all(&directory).unwrap();
        let output_file = directory.join(DEVICES_FILE);
        std::fs::write(&output_file, devices_output).unwrap();
        let marker = directory.join(INVOKED_FILE);
        let script = link_shared_fake_adb(&directory);
        (script, marker, directory)
    }

    /// A deterministic fake `adb` that presents one trusted synthetic device
    /// and answers the connect/input subcommands a successful execute needs.
    /// No physical device, credential or account is involved.
    #[cfg(unix)]
    fn fake_connected_adb() -> (std::path::PathBuf, std::path::PathBuf, std::path::PathBuf) {
        let unique = unique_fixture_name("mgo-adb-connected-test");
        let directory = std::env::temp_dir().join(unique);
        std::fs::create_dir_all(&directory).unwrap();
        let output_file = directory.join(DEVICES_FILE);
        std::fs::write(
            &output_file,
            "List of devices attached\nSYNTHETICDEVICE01     device usb:1-1 transport_id:1\n",
        )
        .unwrap();
        let marker = directory.join(INVOKED_FILE);
        let script = link_shared_fake_adb(&directory);
        (script, marker, directory)
    }

    #[cfg(unix)]
    #[test]
    fn adb_backend_fails_closed_without_a_connected_device() {
        let (script, marker, directory) = fake_adb("List of devices attached\n");
        let backend = AdbAndroidBackend::new(script.display().to_string(), None);
        let status = backend.status();
        assert!(!status.mock);
        assert_eq!(status.name, "android-adb");
        assert_eq!(status.transport, "adb");
        assert!(!status.real_device);
        assert!(!status.online);
        assert_eq!(status.real_transport_calls, 0);
        assert_eq!(status.action_calls, 0);
        assert_eq!(status.action_attempts, 0);
        assert_eq!(status.last_action, None);
        assert!(!status.input_reached_device);
        assert_eq!(
            backend.execute(&Action::Tap { x: 1, y: 2 }, Duration::from_secs(1)),
            Err(ControlError::Disconnected)
        );
        // The attempted device-bound call is counted honestly even though the
        // transport rejected it before spawning anything (the marker stays
        // absent); there is no success and no mock fallback.
        let refused = backend.status();
        assert_eq!(
            refused.real_transport_calls, 1,
            "a refused execute is still an honest real transport attempt"
        );
        assert_eq!(
            refused.action_calls, 0,
            "a refused execute must not be reported as an executed action"
        );
        assert_eq!(
            refused.action_attempts, 1,
            "the refused execute is still one attempt"
        );
        assert_eq!(
            refused.last_action, None,
            "last_action must not imply a refused attempt reached the device"
        );
        assert!(!refused.input_reached_device);
        assert!(
            !marker.exists(),
            "a no-device execute must not spawn adb at all"
        );
        let _ = std::fs::remove_dir_all(directory);
    }

    #[cfg(unix)]
    #[test]
    fn adb_backend_reports_an_unauthorized_device_and_fails_closed() {
        // Synthetic serial and USB location: no real device identifier is
        // persisted in the repository.
        let fixture = "List of devices attached\n\
            SYNTHETICDEVICE01     unauthorized usb:1-1 transport_id:1\n";
        let (script, marker, directory) = fake_adb(fixture);
        let backend = AdbAndroidBackend::new(script.display().to_string(), None);

        let devices = backend.discover_devices().unwrap();
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].device_id, "android-1");
        assert!(!devices[0].online);
        assert_eq!(devices[0].trust, TrustState::PairingRequired);
        // A repeated discovery keeps the opaque device id stable.
        let again = backend.discover_devices().unwrap();
        assert_eq!(again[0].device_id, "android-1");

        let status = backend.status();
        assert!(!status.mock);
        assert!(
            !status.real_device,
            "an unauthorized device is not a controllable real device"
        );
        assert!(!status.online);
        assert_eq!(status.real_transport_calls, 2);
        assert_eq!(
            status.action_calls, 0,
            "read-only discovery must never count as an executed action"
        );
        assert_eq!(status.action_attempts, 0);
        assert_eq!(status.last_action, None);
        assert!(!status.input_reached_device);

        // Pairing is required: connect must refuse before any shell/input call.
        let request = AndroidConnectRequest {
            device_id: "android-1".into(),
            transport: TransportKind::UsbAdb,
            endpoint: None,
            expected_protocol_version: ANDROID_PROTOCOL_VERSION.into(),
        };
        assert_eq!(
            backend.connect_device(&request, Duration::from_secs(1)),
            Err(AndroidError::PairingRequired)
        );
        assert_eq!(
            backend.execute(&Action::Tap { x: 1, y: 2 }, Duration::from_secs(1)),
            Err(ControlError::Disconnected)
        );
        let refused = backend.status();
        assert!(!refused.real_device);
        assert_eq!(refused.action_calls, 0);
        assert_eq!(refused.action_attempts, 1);
        assert_eq!(refused.last_action, None);
        assert!(!refused.input_reached_device);
        assert!(
            marker.exists(),
            "discovery must run through the real transport path"
        );
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn adb_backend_reports_an_explicit_adb_unavailable_failure() {
        let missing = std::env::temp_dir()
            .join(format!("mgo-missing-adb-{}", std::process::id()))
            .join("adb");
        let backend = AdbAndroidBackend::new(missing.display().to_string(), None);
        assert_eq!(
            backend.discover_devices(),
            Err(AndroidError::AdbUnavailable)
        );
        assert_eq!(
            backend.status().real_transport_calls,
            1,
            "a failed discovery is still an honest real transport attempt"
        );
        assert_eq!(backend.status().action_calls, 0);
        assert_eq!(backend.status().action_attempts, 0);
        assert_eq!(
            backend.execute(&Action::Tap { x: 1, y: 2 }, Duration::from_secs(1)),
            Err(ControlError::Disconnected)
        );
        let status = backend.status();
        assert!(!status.mock);
        assert!(!status.real_device);
        assert!(!status.online);
        assert_eq!(
            status.real_transport_calls, 2,
            "the fail-closed execute attempt is counted too"
        );
        assert_eq!(
            status.action_calls, 0,
            "a failed discovery and a refused execute execute nothing"
        );
        assert_eq!(status.action_attempts, 1);
        assert_eq!(status.last_action, None);
        assert!(!status.input_reached_device);
    }

    /// Read-only enumeration is a transport call, never an executed action.
    #[cfg(unix)]
    #[test]
    fn adb_backend_read_only_discovery_is_not_an_executed_action() {
        let (script, _marker, directory) = fake_connected_adb();
        let backend = AdbAndroidBackend::new(script.display().to_string(), None);
        let devices = backend.discover_devices().unwrap();
        assert_eq!(devices.len(), 1);
        let status = backend.status();
        assert_eq!(status.real_transport_calls, 1);
        assert_eq!(
            status.action_calls, 0,
            "discover must not be reported as an executed action"
        );
        assert_eq!(status.action_attempts, 0);
        assert_eq!(status.last_action, None);
        assert!(!status.input_reached_device);
        let _ = std::fs::remove_dir_all(directory);
    }

    /// One successful device input is exactly one executed action.
    #[cfg(unix)]
    #[test]
    fn adb_backend_counts_a_successful_input_as_exactly_one_executed_action() {
        let (script, marker, directory) = fake_connected_adb();
        let backend = AdbAndroidBackend::new(script.display().to_string(), None);
        let request = AndroidConnectRequest {
            device_id: "android-1".into(),
            transport: TransportKind::UsbAdb,
            endpoint: None,
            expected_protocol_version: ANDROID_PROTOCOL_VERSION.into(),
        };
        backend
            .connect_device(&request, Duration::from_secs(1))
            .unwrap();
        let connected = backend.status();
        assert!(connected.real_device && connected.online);
        assert_eq!(
            connected.action_calls, 0,
            "connect is a transport call, not an executed action"
        );
        assert_eq!(connected.action_attempts, 0);
        assert_eq!(connected.last_action, None);
        assert!(!connected.input_reached_device);

        backend
            .execute(&Action::Tap { x: 1, y: 2 }, Duration::from_secs(1))
            .unwrap();
        let after = backend.status();
        assert_eq!(
            after.action_calls, 1,
            "one successful input is exactly one executed action"
        );
        assert_eq!(after.action_attempts, 1);
        assert_eq!(after.last_action.as_deref(), Some("tap"));
        assert!(after.input_reached_device);
        assert_eq!(
            after.real_transport_calls, 2,
            "connect is one backend transport call and the input shell call is the second"
        );
        assert!(marker.exists(), "the input must run through adb");
        let _ = std::fs::remove_dir_all(directory);
    }

    #[cfg(unix)]
    #[test]
    fn adb_backend_reports_input_attempt_while_transport_is_in_flight() {
        use std::{fs, thread, time::Instant};

        let (script, _marker, directory) = fake_connected_adb();
        create_input_gate(&directory);
        let backend = AdbAndroidBackend::new(script.display().to_string(), None);
        let request = AndroidConnectRequest {
            device_id: "android-1".into(),
            transport: TransportKind::UsbAdb,
            endpoint: None,
            expected_protocol_version: ANDROID_PROTOCOL_VERSION.into(),
        };
        backend
            .connect_device(&request, Duration::from_secs(5))
            .unwrap();

        let hold = directory.join(HOLD_INPUT_FILE);
        let started = directory.join(INPUT_STARTED_FILE);
        fs::write(&hold, []).unwrap();
        let (waiting, pending, result) = thread::scope(|scope| {
            let worker = scope
                .spawn(|| backend.execute(&Action::Tap { x: 1, y: 2 }, Duration::from_secs(10)));
            let deadline = Instant::now() + Duration::from_secs(5);
            while !started.exists() && !worker.is_finished() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(10));
            }
            // Only the fake input command writes the marker, and it cannot
            // return successfully until we release it. Poll before releasing.
            let waiting = started.exists() && !worker.is_finished();
            let pending = backend.status();
            release_held_input(&directory);
            (waiting, pending, worker.join().unwrap())
        });
        let finished = backend.status();
        fs::remove_dir_all(directory).unwrap();

        assert!(waiting, "fake input command never reached its gate");
        assert_eq!(pending.action_attempts, 1);
        assert_eq!(pending.action_calls, 0);
        assert_eq!(pending.real_transport_calls, 2);
        assert_eq!(pending.last_action, None);
        assert!(!pending.input_reached_device);
        assert_eq!(result, Ok(()));
        assert_eq!(finished.action_attempts, 1);
        assert_eq!(finished.action_calls, 1);
        assert_eq!(finished.real_transport_calls, 2);
        assert_eq!(finished.last_action.as_deref(), Some("tap"));
        assert!(finished.input_reached_device);
    }

    #[cfg(unix)]
    #[test]
    fn adb_success_snapshot_is_atomic() {
        let (script, _, directory) = fake_connected_adb();
        let backend = AdbAndroidBackend::new(script.display().to_string(), None);
        let request = AndroidConnectRequest {
            device_id: "android-1".into(),
            transport: TransportKind::UsbAdb,
            endpoint: None,
            expected_protocol_version: ANDROID_PROTOCOL_VERSION.into(),
        };
        backend
            .connect_device(&request, Duration::from_secs(5))
            .unwrap();
        crate::tests::check_success_snapshot(&backend, true);
        std::fs::remove_dir_all(directory).unwrap();
    }

    /// `action_calls` and `action_attempts` mean the same thing on the ADB and
    /// mock backends. A successful ADB input sets `input_reached_device`; a mock
    /// leaves it false. The flag records transport-boundary success only: it does
    /// not distinguish hardware from an emulator or establish remote shell success.
    #[cfg(unix)]
    #[test]
    fn executed_action_counter_has_the_same_meaning_for_mock_and_adb() {
        let (script, _marker, directory) = fake_connected_adb();
        let adb = AdbAndroidBackend::new(script.display().to_string(), None);
        let request = AndroidConnectRequest {
            device_id: "android-1".into(),
            transport: TransportKind::UsbAdb,
            endpoint: None,
            expected_protocol_version: ANDROID_PROTOCOL_VERSION.into(),
        };
        adb.connect_device(&request, Duration::from_secs(1))
            .unwrap();
        adb.execute(&Action::Tap { x: 1, y: 2 }, Duration::from_secs(1))
            .unwrap();

        let mock = crate::MockAndroidBackend::new(crate::MockFailure::None, Duration::ZERO);
        mock.execute(&Action::Tap { x: 1, y: 2 }, Duration::from_secs(1))
            .unwrap();

        let adb_status = adb.status();
        let mock_status = mock.status();
        assert_eq!(adb_status.action_calls, 1);
        assert_eq!(mock_status.action_calls, 1);
        assert_eq!(adb_status.action_attempts, 1);
        assert_eq!(mock_status.action_attempts, 1);
        assert_eq!(adb_status.last_action, mock_status.last_action);
        assert!(adb_status.input_reached_device);
        assert!(
            !mock_status.input_reached_device,
            "a mock execution never reached a device"
        );

        // A failed attempt raises the attempt count but not the executed count,
        // on both backends.
        let failed_mock =
            crate::MockAndroidBackend::new(crate::MockFailure::Disconnect, Duration::ZERO);
        assert_eq!(
            failed_mock.execute(&Action::Tap { x: 0, y: 0 }, Duration::from_secs(1)),
            Err(ControlError::Disconnected)
        );
        let failed = failed_mock.status();
        assert_eq!(failed.action_calls, 0);
        assert_eq!(failed.action_attempts, 1);
        assert_eq!(failed.last_action, None);
        assert!(!failed.input_reached_device);
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn adb_capabilities_are_explicit_about_validation_and_clipboard_blocks() {
        let backend = AdbAndroidBackend::new("adb", None);
        let matrix = backend.capability_matrix();
        assert!(matrix.iter().any(|record| {
            record.capability == AndroidCapability::ClipboardRead
                && record.state == CapabilityState::Blocked
        }));
        assert!(matrix.iter().any(|record| {
            record.capability == AndroidCapability::ClipboardWrite
                && record.state == CapabilityState::Blocked
        }));
        assert!(matrix.iter().any(|record| {
            record.capability == AndroidCapability::VideoObservation
                && record.state == CapabilityState::NotRealDeviceVerified
        }));
        assert!(!backend.status().real_device);
    }

    #[test]
    fn adb_human_authority_fails_closed_without_a_broker_verifier() {
        let backend = AdbAndroidBackend::new("adb", None);
        let grant_id = GrantId::new("grant-1").unwrap();
        assert_eq!(
            backend.validate_grant(&grant_id, "android-1", "session-1", 1, 1),
            Err(AndroidError::BrokerUnavailable)
        );
        assert!(backend.active_grants().is_empty());
        assert!(backend.revoke_grants().unwrap().is_empty());
    }
}
