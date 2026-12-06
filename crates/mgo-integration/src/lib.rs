//! Cross-work-package integration tests and mock-only wiring.
//!
//! This crate establishes compile/test integration evidence only. It does not
//! provide a transport, persistent store, native platform adapter, UI runtime,
//! or real-device capability.

#![forbid(unsafe_code)]

pub mod target_results;

#[cfg(test)]
mod cross_work_package_tests;
#[cfg(test)]
mod direction_d_tests;
