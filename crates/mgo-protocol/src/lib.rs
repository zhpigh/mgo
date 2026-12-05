use mgo_core::Action;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    ListDevices,
    AcquireLease {
        device_id: String,
        ttl_ms: u64,
        actor_id: String,
    },
    ReleaseLease {
        lease_id: u64,
        fence: u64,
    },
    TakeOver {
        device_id: String,
    },
    Execute {
        lease_id: u64,
        fence: u64,
        action: Action,
    },
    GetStatus {
        device_id: String,
    },
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Response {
    pub ok: bool,
    pub data: Value,
}
impl Response {
    fn data(data: Value) -> Self {
        Self { ok: true, data }
    }
    fn error(code: &str) -> Self {
        Self {
            ok: false,
            data: json!({"error":code}),
        }
    }
}
/// The wire mirror deliberately excludes free text and frame bytes. This is a local-only protocol.
pub fn handle(req: Request, core: &mgo_core::Controller) -> Response {
    match req {
        Request::ListDevices => Response::data(
            json!({"devices":[{"id":"local","online":true,"backend":"mock","capabilities":core.capabilities()}]}),
        ),
        Request::AcquireLease { ttl_ms, .. } => {
            match core.acquire_ai(std::time::Duration::from_millis(ttl_ms)) {
                Ok(l) => Response::data(json!({"lease_id":l.id,"fence":l.fence})),
                Err(e) => Response::error(&format!("{e:?}")),
            }
        }
        Request::ReleaseLease { lease_id, fence } => {
            let l = mgo_core::Lease {
                id: lease_id,
                fence,
                expires: std::time::Instant::now() + std::time::Duration::from_secs(86400),
            };
            match core.release_ai(&l) {
                Ok(()) => Response::data(json!({})),
                Err(e) => Response::error(&format!("{e:?}")),
            }
        }
        Request::TakeOver { .. } => {
            core.take_over();
            Response::data(json!({"owner":"human"}))
        }
        Request::Execute {
            lease_id,
            fence,
            action,
        } => {
            let l = mgo_core::Lease {
                id: lease_id,
                fence,
                expires: std::time::Instant::now() + std::time::Duration::from_secs(86400),
            };
            let kind = redact_action(&action);
            match core.submit(&l, action) {
                Ok(()) => match core.drain_one(std::time::Duration::from_secs(2)) {
                    Ok(_) => Response::data(json!({"executed":kind})),
                    Err(e) => Response::error(&format!("{e:?}")),
                },
                Err(e) => Response::error(&format!("{e:?}")),
            }
        }
        Request::GetStatus { .. } => {
            Response::data(json!({"owner":"unknown","capabilities":core.capabilities()}))
        }
    }
}
pub fn redact_action(action: &Action) -> Value {
    match action {
        Action::Tap { x, y } => json!({"tap":{"x":x,"y":y}}),
        Action::Swipe { x1, y1, x2, y2 } => json!({"swipe":{"x1":x1,"y1":y1,"x2":x2,"y2":y2}}),
        Action::InputText { .. } => json!({"input_text":"[redacted]"}),
        Action::PressKey { key } => json!({"press_key":key}),
    }
}
pub fn redact_text(input: &str) -> String {
    let mut map = BTreeMap::new();
    for line in input.lines() {
        for token in line.split(|c: char| !c.is_alphanumeric()) {
            if token.len() >= 8 && token.chars().any(|c| c.is_ascii_digit()) {
                map.insert(token.to_string(), "[redacted]".to_string());
            }
        }
    }
    let mut out = input.to_string();
    for (k, v) in map {
        out = out.replace(&k, &v);
    }
    out
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn text_never_persisted() {
        assert_eq!(redact_text("password=secret123"), "password=[redacted]");
        assert_eq!(
            redact_action(&Action::InputText {
                text: "secret".into()
            }),
            json!({"input_text":"[redacted]"})
        );
    }
}
