use std::{
    env, fs,
    path::PathBuf,
    sync::Mutex,
    thread,
    time::{Duration, Instant},
};

use mgo_desktop_core::{DesktopSnapshot, DesktopTransport, MockTransport};
use tauri::Manager;

struct AppState {
    transport: Mutex<MockTransport>,
    started: Instant,
    ready_file: Mutex<Option<PathBuf>>,
}

#[tauri::command]
fn get_snapshot(state: tauri::State<'_, AppState>) -> DesktopSnapshot {
    // One diagnostic line per page load: it proves the WebView loaded the
    // embedded UI and that the JavaScript-to-Rust IPC round trip works.
    eprintln!(
        "diagnostic: get_snapshot invoked at {} ms after process start",
        state.started.elapsed().as_millis()
    );
    state.transport.lock().expect("transport lock").snapshot()
}

#[tauri::command]
fn select_device(
    state: tauri::State<'_, AppState>,
    device_id: String,
) -> Result<DesktopSnapshot, String> {
    state
        .transport
        .lock()
        .expect("transport lock")
        .select_device(&device_id)
}

#[tauri::command]
fn get_ready_path(state: tauri::State<'_, AppState>) -> Option<String> {
    state
        .ready_file
        .lock()
        .expect("ready-file lock")
        .as_ref()
        .map(|path| path.to_string_lossy().into_owned())
}

#[tauri::command]
fn mark_ready(state: tauri::State<'_, AppState>, path: String) -> Result<(), String> {
    let expected = state.ready_file.lock().expect("ready-file lock").clone();
    let supplied = PathBuf::from(&path);
    if expected.as_ref() != Some(&supplied) {
        return Err("ready path does not match this process".into());
    }
    fs::write(&path, format!("{}\n", state.started.elapsed().as_nanos()))
        .map_err(|error| format!("cannot write ready marker: {error}"))
}

fn parse_args() -> (Option<PathBuf>, Option<u64>) {
    let mut ready_file = None;
    let mut auto_exit_ms = None;
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--ready-file" => ready_file = args.next().map(PathBuf::from),
            "--auto-exit-ms" => {
                auto_exit_ms = args.next().and_then(|value| value.parse::<u64>().ok());
            }
            _ => {}
        }
    }
    (ready_file, auto_exit_ms)
}

fn main() {
    let (ready_file, auto_exit_ms) = parse_args();
    let state = AppState {
        transport: Mutex::new(MockTransport::default()),
        started: Instant::now(),
        ready_file: Mutex::new(ready_file),
    };

    tauri::Builder::default()
        .manage(state)
        .invoke_handler(tauri::generate_handler![
            get_snapshot,
            select_device,
            get_ready_path,
            mark_ready
        ])
        .setup(move |app| {
            let window = app.get_webview_window("main").expect("main window");
            window
                .show()
                .map_err(|error| format!("cannot show window: {error}"))?;
            if let Some(milliseconds) = auto_exit_ms {
                let handle = app.handle().clone();
                thread::spawn(move || {
                    thread::sleep(Duration::from_millis(milliseconds));
                    let _ = handle.exit(0);
                });
            }
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("mgo Tauri shell failed");
}
