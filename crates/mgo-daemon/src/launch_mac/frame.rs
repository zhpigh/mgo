//! Private B1 lane protocol: frame delivery and the frame-bound human sink.
//!
//! This module is **not** a second public protocol. It is the daemon-side
//! implementation of two capabilities the B1 acceptance row needs:
//!
//! 1. A frame provider bound to one authorized USB device/session. It emits the
//!    shared `FrameSubscriptionKey` / `FrameDeliveryToken` / `FrameMetadata`
//!    projection (unchanged shared types) plus the in-memory pixels.
//! 2. A frame-bound human input sink. It turns a client request that names
//!    the frame it was aimed at into a `submit_human` call on the *same*
//!    session, after the runtime has issued a grant.
//!
//! The frame-generation gate is the load-bearing part: a request is refused
//! unless the frame sequence, the credit generation and the transform
//! generation still match the frame the client actually saw. Without it a
//! delayed tap could land on a screen that has since changed.
//!
//! The shared `SubmitHuman` wire carries no frame-generation field. This lane
//! therefore carries the generation inside the *private* request struct and
//! binds it to the shared action before it reaches the shared runtime. The
//! minimal shared diff that would make this first-class is recorded in
//! `evidence/`; it is not applied here.

use std::{sync::Mutex, time::Instant};

use mgo_core::phase1::{
    action::ActionPayload,
    observation::{FrameDeliveryToken, FrameMetadata, FrameSubscriptionKey},
    result::OperationResult,
};
use serde::{Deserialize, Serialize};

use super::FrameReady;

/// The private client request for one frame-bound human action.
///
/// The shape mirrors what the console's frame consumer already produces, so
/// the console does not need a second protocol: it names the frame it was
/// aimed at and the device-domain action.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct FrameInputRequest {
    pub device_id: String,
    pub session_id: String,
    pub stream_id: String,
    pub subscription_id: String,
    pub frame_sequence: u64,
    pub credit_generation: u64,
    pub transform_generation: u64,
    #[serde(default)]
    pub operation_id: Option<String>,
    #[serde(default)]
    pub idempotency_key: Option<String>,
    pub action: FrameActionPayload,
}

/// The device-domain action a frame-bound request may carry.
#[derive(Debug, Clone, Deserialize)]
#[serde(
    tag = "action",
    content = "params",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub(super) enum FrameActionPayload {
    Tap { x: u32, y: u32 },
    Swipe { x1: u32, y1: u32, x2: u32, y2: u32 },
}

impl FrameActionPayload {
    pub(super) fn into_domain(self) -> ActionPayload {
        match self {
            Self::Tap { x, y } => ActionPayload::Tap { x, y },
            Self::Swipe { x1, y1, x2, y2 } => ActionPayload::Swipe { x1, y1, x2, y2 },
        }
    }
}

/// The private response for one frame-bound human action.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum FrameInputOutcome {
    Accepted { result: Box<OperationResult> },
}

/// The frame-generation gate.
///
/// It records the newest frame the provider has published for the session and
/// compares the generations a client claims to have seen against it. A
/// request is admitted only when it names the exact current frame. Anything
/// older is refused rather than silently retargeted.
#[derive(Debug)]
pub(crate) struct FrameGenerationGate {
    latest: Mutex<Option<FrameGeneration>>,
}

/// The generation triple of one published frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct FrameGeneration {
    pub sequence: u64,
    pub credit_generation: u64,
    pub transform_generation: u64,
    pub key: FrameSubscriptionKey,
}

impl FrameGenerationGate {
    pub(super) fn new() -> Self {
        Self {
            latest: Mutex::new(None),
        }
    }

    /// Publish a frame's generations. Only a strictly newer sequence for the
    /// same key replaces the recorded generation.
    pub(super) fn publish(&self, key: &FrameSubscriptionKey, metadata: &FrameMetadata) {
        let generation = FrameGeneration {
            sequence: metadata.sequence,
            credit_generation: 1,
            transform_generation: metadata.display_transform.generation.get(),
            key: key.clone(),
        };
        let mut latest = self.latest.lock().unwrap();
        match &*latest {
            Some(current) if current.key == *key && current.sequence >= generation.sequence => {}
            _ => *latest = Some(generation),
        }
    }

    /// Check a client's claimed generations against the current frame.
    pub(super) fn check(
        &self,
        key: &FrameSubscriptionKey,
        sequence: u64,
        credit_generation: u64,
        transform_generation: u64,
    ) -> Result<FrameGeneration, &'static str> {
        let latest = self.latest.lock().unwrap();
        let current = latest.as_ref().ok_or("no_frame_published")?;
        if current.key != *key {
            return Err("frame_binding_mismatch");
        }
        if current.sequence != sequence {
            return Err("stale_frame_sequence");
        }
        if current.credit_generation != credit_generation {
            return Err("stale_credit_generation");
        }
        if current.transform_generation != transform_generation {
            return Err("stale_transform_generation");
        }
        Ok(current.clone())
    }
}

/// The private client request for the next frame of the selected session.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct FrameNextRequest {
    pub device_id: String,
    pub session_id: String,
    pub stream_id: String,
    pub subscription_id: String,
}

/// One published frame, as delivered to the console.
///
/// This is the shared `FrameReady` projection plus the in-memory pixels. The
/// projection fields are the shared contract types unchanged; only the
/// transport wrapper around them is private to this lane.
#[derive(Debug, Clone, Serialize)]
pub(super) struct FrameDelivery {
    pub key: FrameSubscriptionKey,
    pub token: FrameDeliveryToken,
    pub metadata: Box<FrameMetadata>,
    /// Base64 PNG pixels. They exist only in this response and are never
    /// stored, logged, audited, or written to disk.
    pub pixels_base64: String,
}

impl From<&FrameReady> for FrameDelivery {
    fn from(ready: &FrameReady) -> Self {
        Self {
            key: ready.key.clone(),
            token: ready.token.clone(),
            metadata: Box::new(ready.metadata.clone()),
            pixels_base64: base64_encode(&ready.frame.bytes),
        }
    }
}

/// Minimal standard-library base64 encoder. The lane has no dependency on an
/// image or encoding crate.
pub(super) fn base64_encode(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut output = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        output.push(ALPHABET[((triple >> 18) & 0x3f) as usize] as char);
        output.push(ALPHABET[((triple >> 12) & 0x3f) as usize] as char);
        output.push(if chunk.len() > 1 {
            ALPHABET[((triple >> 6) & 0x3f) as usize] as char
        } else {
            '='
        });
        output.push(if chunk.len() > 2 {
            ALPHABET[(triple & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    output
}

/// The private deadline used by one frame capture.
pub(super) fn capture_deadline() -> Instant {
    Instant::now() + std::time::Duration::from_secs(5)
}
