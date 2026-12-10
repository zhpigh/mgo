#![cfg(target_os = "linux")]

use mgo_backends::linux::{
    LINUX_LOCAL_DEVICE_ID, LinuxDesktopBackend, LinuxSessionEnvOverride, query_x11_pointer_position,
};
use mgo_core::{
    Action, BackendError, ConnectionState, ControlBackend, HumanInputEvent, VideoCodecKind,
};

#[tokio::test]
async fn wayland_session_fails_closed_with_explicit_reason_and_false_capabilities() {
    let backend = LinuxDesktopBackend::with_session_env_override(
        "test-linux-wayland",
        LinuxSessionEnvOverride {
            display: Some(":99".to_string()),
            wayland_display: Some("wayland-0".to_string()),
            xdg_session_type: Some("wayland".to_string()),
        },
    );

    let devs = backend.discover().await;
    assert_eq!(devs.len(), 1);
    let dev = &devs[0];
    assert_eq!(dev.id, LINUX_LOCAL_DEVICE_ID);
    assert_eq!(dev.state, ConnectionState::Unavailable);
    assert!(!dev.capabilities.video_stream);
    assert!(!dev.capabilities.screenshot_rgba);
    assert!(!dev.capabilities.pointer);
    assert!(!dev.capabilities.keyboard);
    assert!(!dev.capabilities.text_input);
    assert!(!dev.capabilities.launch_app);
    assert!(
        dev.detail
            .as_deref()
            .unwrap_or("")
            .contains("WaylandSessionUnsupported"),
        "expected WaylandSessionUnsupported detail, got: {:?}",
        dev.detail
    );

    let err = backend
        .latest_rgba(LINUX_LOCAL_DEVICE_ID)
        .await
        .unwrap_err();
    assert!(matches!(err, BackendError::Unavailable(_)));
    assert!(err.to_string().contains("WaylandSessionUnsupported"));

    let err_act = backend
        .execute_action(LINUX_LOCAL_DEVICE_ID, &Action::Tap { x: 10, y: 10 }, false)
        .await
        .unwrap_err();
    assert!(matches!(err_act, BackendError::Unavailable(_)));
    assert!(err_act.to_string().contains("WaylandSessionUnsupported"));

    let err_human = backend
        .inject_human_input(
            LINUX_LOCAL_DEVICE_ID,
            &HumanInputEvent::PointerMove { x: 10, y: 10 },
        )
        .await
        .unwrap_err();
    assert!(matches!(err_human, BackendError::Unavailable(_)));
}

#[tokio::test]
async fn unset_display_fails_closed_cleanly() {
    let backend = LinuxDesktopBackend::with_session_env_override(
        "test-linux-headless",
        LinuxSessionEnvOverride {
            display: None,
            wayland_display: None,
            xdg_session_type: None,
        },
    );

    let devs = backend.discover().await;
    assert_eq!(devs.len(), 1);
    assert_eq!(devs[0].state, ConnectionState::Unavailable);
    assert!(!devs[0].capabilities.video_stream);
    assert!(!devs[0].capabilities.screenshot_rgba);
    assert!(!devs[0].capabilities.pointer);
    assert!(!devs[0].capabilities.keyboard);
    assert!(
        devs[0]
            .detail
            .as_deref()
            .unwrap_or("")
            .contains("DISPLAY not set")
    );

    assert!(matches!(
        backend.latest_rgba(LINUX_LOCAL_DEVICE_ID).await,
        Err(BackendError::Unavailable(_))
    ));
    assert!(matches!(
        backend
            .execute_action(LINUX_LOCAL_DEVICE_ID, &Action::Home, false)
            .await,
        Err(BackendError::Unavailable(_))
    ));
}

#[tokio::test]
async fn real_xvfb_x11_capture_stream_and_xtest_injection() {
    let require_xvfb = std::env::var("MGO_REQUIRE_XVFB").is_ok_and(|v| v == "1" || v == "true");
    let display = std::env::var("DISPLAY")
        .ok()
        .filter(|v| !v.trim().is_empty());
    let wayland = std::env::var("WAYLAND_DISPLAY")
        .ok()
        .filter(|v| !v.trim().is_empty());

    if display.is_none() || wayland.is_some() {
        if require_xvfb {
            panic!(
                "MGO_REQUIRE_XVFB is set but X11 session is unavailable (DISPLAY={display:?}, WAYLAND_DISPLAY={wayland:?})"
            );
        }
        eprintln!(
            "skipping real Xvfb X11 test (DISPLAY={display:?}, WAYLAND_DISPLAY={wayland:?}); set MGO_REQUIRE_XVFB=1 under xvfb-run to enforce"
        );
        return;
    }

    let backend = LinuxDesktopBackend::new("test-xvfb-node");

    // 1. Discover real Xvfb display & verify truthful capabilities
    let devs = backend.discover().await;
    assert_eq!(devs.len(), 1);
    let dev = &devs[0];
    assert_eq!(dev.id, LINUX_LOCAL_DEVICE_ID);
    assert_eq!(dev.state, ConnectionState::Ready, "detail={:?}", dev.detail);
    assert!(!dev.is_mock);
    assert!(dev.width > 0 && dev.height > 0);
    assert!(dev.capabilities.video_stream);
    assert!(dev.capabilities.screenshot_rgba);
    assert!(dev.capabilities.pointer);
    assert!(dev.capabilities.keyboard);
    assert!(dev.capabilities.text_input);
    assert!(dev.capabilities.launch_app);

    // 2. Real X11 GetImage screen capture
    let frame = backend.latest_rgba(LINUX_LOCAL_DEVICE_ID).await.unwrap();
    assert_eq!(frame.width, dev.width);
    assert_eq!(frame.height, dev.height);
    assert!(frame.captured_at_ms > 0);
    assert_eq!(
        frame.rgba.len(),
        (frame.width as usize) * (frame.height as usize) * 4
    );

    // 3. Real X11 PNG live mirror stream
    let stream = backend.start_stream(LINUX_LOCAL_DEVICE_ID).await.unwrap();
    assert_eq!(stream.codec, VideoCodecKind::Png);
    assert_eq!(stream.width, dev.width);
    assert_eq!(stream.height, dev.height);
    let init_pkt = stream.initial_config.expect("initial PNG packet expected");
    assert!(
        init_pkt.payload.starts_with(b"\x89PNG\r\n\x1a\n"),
        "expected valid PNG header in stream frame"
    );
    backend.stop_stream(LINUX_LOCAL_DEVICE_ID).await.unwrap();

    // 4. Real XTEST pointer injection verified by querying X11 root pointer position
    let tap_res = backend
        .execute_action(
            LINUX_LOCAL_DEVICE_ID,
            &Action::Tap { x: 123, y: 234 },
            false,
        )
        .await
        .unwrap();
    assert!(!tap_res.unknown_outcome);
    assert_eq!(query_x11_pointer_position(None).unwrap(), (123, 234));

    let swipe_res = backend
        .execute_action(
            LINUX_LOCAL_DEVICE_ID,
            &Action::Swipe {
                x1: 50,
                y1: 60,
                x2: 310,
                y2: 240,
                duration_ms: 80,
            },
            false,
        )
        .await
        .unwrap();
    assert!(!swipe_res.unknown_outcome);
    assert_eq!(query_x11_pointer_position(None).unwrap(), (310, 240));

    backend
        .inject_human_input(
            LINUX_LOCAL_DEVICE_ID,
            &HumanInputEvent::PointerMove { x: 200, y: 150 },
        )
        .await
        .unwrap();
    assert_eq!(query_x11_pointer_position(None).unwrap(), (200, 150));

    // 5. Real XTEST keyboard & text injection
    backend
        .execute_action(
            LINUX_LOCAL_DEVICE_ID,
            &Action::Key {
                key: "Return".into(),
            },
            false,
        )
        .await
        .unwrap();
    backend
        .execute_action(
            LINUX_LOCAL_DEVICE_ID,
            &Action::Text { text: "mgo".into() },
            false,
        )
        .await
        .unwrap();
    backend
        .execute_action(LINUX_LOCAL_DEVICE_ID, &Action::Home, false)
        .await
        .unwrap();
    backend
        .execute_action(LINUX_LOCAL_DEVICE_ID, &Action::Back, false)
        .await
        .unwrap();
    backend
        .inject_human_input(
            LINUX_LOCAL_DEVICE_ID,
            &HumanInputEvent::KeyPress {
                key: "Escape".into(),
            },
        )
        .await
        .unwrap();

    // 6. Security & validation checks: unknown device, invalid app_id, simulated unknown outcome
    let unknown_dev = backend
        .execute_action("desktop:other", &Action::Home, false)
        .await
        .unwrap_err();
    assert!(matches!(unknown_dev, BackendError::DeviceNotFound(_)));

    let bad_app = backend
        .execute_action(
            LINUX_LOCAL_DEVICE_ID,
            &Action::LaunchApp {
                app_id: "app; rm -rf /".into(),
            },
            false,
        )
        .await
        .unwrap_err();
    assert!(matches!(bad_app, BackendError::InvalidInput(_)));

    let sim_unk = backend
        .execute_action(LINUX_LOCAL_DEVICE_ID, &Action::Home, true)
        .await
        .unwrap();
    assert!(sim_unk.unknown_outcome);
}
