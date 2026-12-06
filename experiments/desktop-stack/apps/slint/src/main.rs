use std::{
    cell::RefCell,
    env, fs,
    path::PathBuf,
    rc::Rc,
    thread,
    time::{Duration, Instant},
};

use mgo_desktop_core::{DesktopSnapshot, DesktopTransport, MockTransport};
use slint::{ModelRc, VecModel};

slint::include_modules!();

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

fn device_views(snapshot: &DesktopSnapshot) -> Vec<DeviceView> {
    snapshot
        .devices
        .iter()
        .map(|device| DeviceView {
            id: device.id.clone().into(),
            name: device.name.clone().into(),
            platform: device.platform.clone().into(),
            detail: device.detail.clone().into(),
            selected: snapshot.selected_device_id.as_deref() == Some(device.id.as_str()),
        })
        .collect()
}

fn main() {
    let started = Instant::now();
    let (ready_file, auto_exit_ms) = parse_args();
    let window = MainWindow::new().expect("Slint window");
    let transport = Rc::new(RefCell::new(MockTransport::default()));
    let snapshot = transport.borrow().snapshot();

    window.set_devices(ModelRc::new(VecModel::from(device_views(&snapshot))));
    window.set_selected_device(
        snapshot
            .selected_device_id
            .clone()
            .unwrap_or_default()
            .into(),
    );
    window.set_connection_status(snapshot.connection_status.clone().into());
    window.set_mirror_status(snapshot.mirror_status.clone().into());

    let callback_transport = transport.clone();
    let callback_window = window.as_weak();
    window.on_select_device(move |id| {
        let Ok(next) = callback_transport.borrow_mut().select_device(id.as_str()) else {
            return;
        };
        let Some(window) = callback_window.upgrade() else {
            return;
        };
        window.set_selected_device(next.selected_device_id.clone().unwrap_or_default().into());
        window.set_devices(ModelRc::new(VecModel::from(device_views(&next))));
    });

    window.show().expect("cannot show Slint window");

    if let Some(path) = ready_file {
        slint::Timer::single_shot(Duration::from_millis(32), move || {
            let _ = fs::write(path, format!("{}\n", started.elapsed().as_nanos()));
        });
    }
    if let Some(milliseconds) = auto_exit_ms {
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(milliseconds));
            std::process::exit(0);
        });
    }

    window.run().expect("Slint event loop failed");
}
