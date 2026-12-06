//! Out-of-tree socket consumer of the `mgo-sdk` desktop path.
//!
//! This program is not a member of the mgo workspace. It depends on the SDK by
//! path and uses only the SDK's re-exported surface (plus `serde_json`), so it
//! proves the surface an external program actually sees. It never reaches into
//! `mgo-harness`, `mgo-desktop-runtime`, `mgo-core`, or `mgo-protocol`.
//!
//! It is a thin driver, not an authority: it reads a JSON array of calls from
//! stdin, invokes `MgoSdk::desktop` (or the additive
//! `MgoSdk::desktop_with_api_version` for an explicit-version probe) over a
//! real TCP socket, and writes one JSON result per call to stdout. The Python
//! contract `tests/integration/sdk_desktop_socket_contract.py` owns the
//! assertions.
//!
//! The transport is the SDK's re-exported `DesktopTcpTransport`, configured
//! from `MGO_DESKTOP_API_ADDR`. It is the non-production, unauthenticated
//! loopback framing adapter; the daemon listener is loopback-only.

use std::{io::Read, time::Duration};

use mgo_sdk::{CorrelationId, DesktopApiRoute, DesktopTcpTransport, MgoSdk, RequestId};
use serde_json::{json, Value};

fn route_from_op(op: &str) -> Option<DesktopApiRoute> {
    DesktopApiRoute::ALL
        .into_iter()
        .find(|route| route.op() == op)
}

fn main() {
    let mut input = String::new();
    std::io::stdin()
        .read_to_string(&mut input)
        .expect("read calls from stdin");
    let calls: Value = serde_json::from_str(&input).expect("calls must be a JSON array");
    let calls = calls.as_array().expect("calls must be a JSON array");

    let transport =
        DesktopTcpTransport::from_env().expect("MGO_DESKTOP_API_ADDR must name a loopback address");
    let sdk = MgoSdk::new(transport);

    let mut results = Vec::with_capacity(calls.len());
    for call in calls {
        let case = call["case"].as_str().expect("case name").to_string();
        let op = call["route"].as_str().expect("route op");
        let route = route_from_op(op).expect("known desktop route");
        let request_id =
            RequestId::new(call["request_id"].as_str().expect("request_id")).expect("request id");
        let correlation_id =
            CorrelationId::new(call["correlation_id"].as_str().expect("correlation_id"))
                .expect("correlation id");
        let body = call.get("body").cloned().unwrap_or_else(|| json!({}));
        let timeout = Duration::from_millis(call["timeout_ms"].as_u64().unwrap_or(3_000));
        let api_version = call.get("api_version").and_then(Value::as_str);

        let outcome = match api_version {
            Some(version) => sdk.desktop_with_api_version(
                route,
                request_id,
                correlation_id,
                version,
                &body,
                timeout,
            ),
            None => sdk.desktop(route, request_id, correlation_id, &body, timeout),
        };

        let result = match outcome {
            Ok(value) => json!({"case": case, "ok": true, "outcome": value}),
            Err(error) => json!({
                "case": case,
                "ok": false,
                "code": error.code().as_str(),
                "retryable": error.retryable(),
                "delivery": error.delivery(),
            }),
        };
        results.push(result);
    }

    println!("{}", Value::Array(results));
    println!("SDK_DESKTOP_SOCKET_OK");
}
