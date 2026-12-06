//! Non-authoritative iOS platform ports for the daemon-local InputAdapter.
//!
//! `IosRuntime` and the imported runtime journal are intentionally not compiled:
//! SessionRuntime is the sole claim/session/lease/fence/idempotency/audit/human
//! authority.

mod adapter;
mod error;
mod mock;
mod model;
mod plist;
mod public_boundary;
mod transport;

pub mod lockdown;
pub mod native;
pub mod usbmux;
pub mod wda;

pub use adapter::{HumanCredentialScope, HumanTakeoverVerifier, IosAdapter};
pub use error::IosError;
#[cfg(test)]
pub use mock::{DenyAllHumanVerifier, MockHumanVerifier};
pub use mock::{MockFailure, MockIosAdapter, MockIosConfig};
pub use model::*;
pub use native::{NativeIosAdapter, NativeIosConfig};
pub use public_boundary::PublicPlatformBoundary;
pub use transport::{Duplex, LoopbackPortForward, PortForward};
pub use usbmux::{DeviceDiscovery, UsbmuxClient, UsbmuxDevice};
pub use wda::WdaClient;
