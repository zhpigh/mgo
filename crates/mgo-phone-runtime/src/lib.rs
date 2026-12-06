//! Mock-first phone-resident runtime boundary.
//!
//! The Phone Resident Authority is the only local authority. Native platform
//! calls are represented by [`NativeBridge`]; host apps own identity, lifecycle,
//! consent presentation, commands, and host-visible state. No peer state machine
//! or transport is implemented here.

pub mod authority;
pub mod contract_checks;
pub mod harness;
pub mod host_app;
pub mod lifecycle;
pub mod model;
pub mod native;
pub mod peer_integration;
pub mod recovery;
pub mod runtime;
pub mod snapshot;

#[cfg(test)]
mod tests;

pub use authority::PhoneResidentAuthority;
pub use model::*;
pub use native::NativeBridge;
pub use runtime::EmbeddedRuntime;

/// Scan the actual WP4 implementation modules, excluding this checker itself.
pub fn run_contract_checks() -> Vec<crate::contract_checks::BoundaryCheck> {
    crate::contract_checks::check_phone_runtime_source(&[
        ("authority.rs", include_str!("authority.rs")),
        ("harness.rs", include_str!("harness.rs")),
        ("host_app.rs", include_str!("host_app.rs")),
        ("lifecycle.rs", include_str!("lifecycle.rs")),
        ("model.rs", include_str!("model.rs")),
        ("native.rs", include_str!("native.rs")),
        ("peer_integration.rs", include_str!("peer_integration.rs")),
        ("recovery.rs", include_str!("recovery.rs")),
        ("runtime.rs", include_str!("runtime.rs")),
        ("snapshot.rs", include_str!("snapshot.rs")),
    ])
}
