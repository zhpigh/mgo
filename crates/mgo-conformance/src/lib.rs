#![forbid(unsafe_code)]

//! Deterministic, mock-only conformance harness for the Phase 1 domain/wire
//! contract and the final two-mode/four-direction architecture.
//!
//! Nothing in this crate opens a socket, spawns a process, accesses a native API,
//! reads a device, or calls a real adapter. Every fixture and adapter is an
//! in-memory fake with a visible `mock` marker.

pub mod adapters;
pub mod audit;
pub mod authority;
pub mod final_contract;
pub mod fixtures;
pub mod harness;
pub mod model;
pub mod observation;
pub mod policy;
pub mod remediated_transfer;
pub mod result_table;
pub mod target_result;
pub mod transfer;
pub mod version;

pub use harness::{Harness, HarnessReport};
pub use model::{DeploymentMode, Direction, ErrorCode, Fixture, WasDispatched, MOCK_ONLY};

/// Stable crate identifier used by vector manifests and reports.
pub const CRATE_ID: &str = "mgo-conformance";

/// Vector schema implemented by the JSON files in `vectors/`.
pub const VECTOR_SCHEMA: &str = "mgo.conformance.vector.v1";
