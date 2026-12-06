//! Host runtime library for the WP3 mock-first daemon integration.
//!
//! This crate surface is intentionally additive. The WP1 `PeerBridgePort` is
//! consumed by `host_runtime::peer_integration`; pairing, transport, remote
//! session/lease, and endpoint lifecycle implementations remain out of scope.

pub mod desktop_runtime;
pub mod host_runtime;
pub mod http;
pub mod phone_api;

/// Bind the listener that serves the browser console and its loopback RPC
/// endpoints.
///
/// This lives beside the library module rather than in the daemon binary so
/// the console owns its own socket setup; the binary keeps binding the JSON
/// transport listener directly.
pub fn bind_http_listener(addr: &str) -> std::io::Result<std::net::TcpListener> {
    std::net::TcpListener::bind(addr)
}
