//! Host runtime library for the WP3 mock-first daemon integration.
//!
//! This crate surface is intentionally additive. The WP1 `PeerBridgePort` is
//! consumed by `host_runtime::peer_integration`; pairing, transport, remote
//! session/lease, and endpoint lifecycle implementations remain out of scope.

// The desktop authority runtime lives in its own crate so native backends and
// the desktop host can depend on it without depending on the daemon. This
// re-export keeps every existing `mgo_daemon::desktop_runtime::...` path valid.
pub use mgo_desktop_runtime::desktop_runtime;

pub mod host_runtime;
pub mod http;
pub mod phone_api;
pub mod phone_api_server;
