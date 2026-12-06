//! Additive desktop authority runtime; the phone-scoped WP3 runtime is unchanged.

pub mod mock_store;
pub mod model;
pub mod runtime;
pub mod system;

#[cfg(test)]
mod tests;

pub use mock_store::MockDesktopAuthorityStore;
pub use model::{DesktopAuditSink, NoopDesktopAuditSink, UnavailableDesktopAuthorityStore};
pub use runtime::{DesktopAuthorityRuntime, DesktopClock, ManualDesktopClock};
pub use system::{MAX_IN_MEMORY_AUDIT_RECORDS, MemoryDesktopAuditSink, SystemDesktopClock};
