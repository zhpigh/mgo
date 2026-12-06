//! Additive desktop authority runtime; the phone-scoped WP3 runtime is unchanged.

pub mod mock_store;
pub mod model;
pub mod runtime;

#[cfg(test)]
mod tests;

pub use mock_store::MockDesktopAuthorityStore;
pub use model::{NoopDesktopAuditSink, UnavailableDesktopAuthorityStore};
pub use runtime::{DesktopAuthorityRuntime, DesktopClock, ManualDesktopClock};
