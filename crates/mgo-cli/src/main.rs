use mgo_core::Controller;
use mgo_protocol::Request;
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let req = match a.get(1).map(String::as_str) {
        Some("list-devices") => Request::ListDevices,
        Some("status") => Request::GetStatus {
            device_id: "local".into(),
        },
        Some("acquire") => Request::AcquireLease {
            device_id: "local".into(),
            ttl_ms: 5000,
            actor_id: "cli".into(),
        },
        Some("takeover") => Request::TakeOver {
            device_id: "local".into(),
        },
        Some("release") => {
            let id = a.get(2).and_then(|x| x.parse().ok()).unwrap_or(0);
            Request::ReleaseLease {
                lease_id: id,
                fence: id,
            }
        }
        Some("tap") => Request::Execute {
            lease_id: a.get(2).and_then(|x| x.parse().ok()).unwrap_or(0),
            fence: a.get(3).and_then(|x| x.parse().ok()).unwrap_or(0),
            action: mgo_core::Action::Tap {
                x: a.get(4).and_then(|x| x.parse().ok()).unwrap_or(0),
                y: a.get(5).and_then(|x| x.parse().ok()).unwrap_or(0),
            },
        },
        _ => {
            eprintln!(
                "usage: mgo list-devices|status|acquire|takeover|release <fence>|tap <fence> <fence> <x> <y>"
            );
            std::process::exit(2)
        }
    };
    let c = Controller::new(None);
    let r = mgo_protocol::handle(req, &c);
    println!("{}", serde_json::to_string(&r).unwrap());
    if !r.ok {
        std::process::exit(1)
    }
}
