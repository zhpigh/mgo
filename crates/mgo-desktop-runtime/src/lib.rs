//! Desktop direction (Direction A) authority runtime and daemon-local API.
//!
//! This crate was extracted from `mgo-daemon` so the native desktop backends and
//! the desktop host can share the single [`desktop_runtime::DesktopAuthorityRuntime`]
//! without depending on the daemon (which would create a Cargo cycle). The
//! `desktop_runtime` module is a pure relocation: its public API and its
//! deterministic tests are unchanged.
//!
//! The phone direction is not modelled here. It stays in `mgo-daemon` and its
//! `phone_api` module, with its own authority runtime and its own listener.

pub mod desktop_runtime;

pub mod api;
