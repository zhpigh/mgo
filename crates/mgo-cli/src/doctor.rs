use mgo_backends::{
    AndroidBackend, IosBackend, discover_adb_binary, discover_ffmpeg_binary, discover_hdc_binary,
    discover_scrcpy_server_jar, macos_accessibility_trusted, macos_display_size,
};
use mgo_core::{ConnectionState, ControlBackend, DeviceDescriptor, Platform};
use serde::Serialize;
use std::time::Duration;

#[derive(Debug, Serialize)]
pub struct DoctorReport {
    pub host_platform: Platform,
    pub adb_path: Option<String>,
    pub scrcpy_server_path: Option<String>,
    pub ffmpeg_path: Option<String>,
    pub hdc_path: Option<String>,
    pub android_devices_total: usize,
    pub android_devices_ready: usize,
    pub android_devices_unauthorized: usize,
    pub ios_devices_total: usize,
    pub ios_devices_ready: usize,
    pub ios_devices_control_ready: usize,
    pub ios_devices: Vec<DeviceDescriptor>,
    pub macos_accessibility_trusted: bool,
    pub macos_display_size: Option<[u32; 2]>,
    pub daemon_url: String,
    pub daemon_reachable: bool,
}

pub async fn run_doctor(daemon_url: &str) -> DoctorReport {
    let adb = discover_adb_binary();
    let scrcpy = discover_scrcpy_server_jar();
    let ffmpeg = discover_ffmpeg_binary();
    let hdc = discover_hdc_binary();

    let android = AndroidBackend::new("doctor");
    let android_devs = android.discover().await;
    let ready = android_devs
        .iter()
        .filter(|d| d.state == ConnectionState::Ready)
        .count();
    let unauth = android_devs
        .iter()
        .filter(|d| d.state == ConnectionState::Unauthorized)
        .count();

    let ios = IosBackend::new("doctor");
    let ios_devs = ios.discover().await;
    let ios_ready = ios_devs
        .iter()
        .filter(|d| d.state == ConnectionState::Ready)
        .count();
    let ios_control_ready = ios_devs
        .iter()
        .filter(|d| d.state == ConnectionState::Ready && d.capabilities.touch)
        .count();

    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_millis(800))
        .build()
        .expect("http client");
    let daemon_reachable = client
        .get(format!(
            "{}/api/v2/health",
            daemon_url.trim_end_matches('/')
        ))
        .send()
        .await
        .is_ok_and(|r| r.status().is_success());

    let (mw, mh) = macos_display_size();

    DoctorReport {
        host_platform: Platform::current_host(),
        adb_path: adb.map(|p| p.display().to_string()),
        scrcpy_server_path: scrcpy.map(|p| p.display().to_string()),
        ffmpeg_path: ffmpeg.map(|p| p.display().to_string()),
        hdc_path: hdc.map(|p| p.display().to_string()),
        android_devices_total: android_devs.len(),
        android_devices_ready: ready,
        android_devices_unauthorized: unauth,
        ios_devices_total: ios_devs.len(),
        ios_devices_ready: ios_ready,
        ios_devices_control_ready: ios_control_ready,
        ios_devices: ios_devs,
        macos_accessibility_trusted: macos_accessibility_trusted(),
        macos_display_size: (mw > 0 && mh > 0).then_some([mw, mh]),
        daemon_url: daemon_url.to_string(),
        daemon_reachable,
    }
}
