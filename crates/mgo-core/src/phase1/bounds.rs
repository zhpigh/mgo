//! Shared, fail-closed bounds for every public Phase 1 boundary.
//!
//! Limits are deliberately independent of transport framing: callers enforce
//! the serialized request-byte limit before parsing and then enforce semantic
//! limits after parsing.

use crate::phase1::error::ContractError;

pub const MAX_REQUEST_BYTES: usize = 1_048_576;
pub const MAX_EVENT_BYTES: usize = 1_048_576;
pub const MAX_TEXT_BYTES: usize = 16_384;
pub const MAX_PROOF_BYTES: usize = 65_536;
pub const MAX_EVIDENCE_BYTES: usize = 16_384;
pub const MAX_COLLECTION_ITEMS: usize = 1_024;
pub const MAX_TRANSFER_RECORDS: usize = 4_096;
pub const MAX_CAPABILITY_RECORDS: usize = 256;
pub const MAX_OBSERVATION_NODES: usize = 4_096;

pub fn text(value: &str, maximum: usize) -> Result<(), ContractError> {
    if value.len() <= maximum {
        Ok(())
    } else {
        Err(ContractError::InvalidRequest)
    }
}

pub fn collection(length: usize, maximum: usize) -> Result<(), ContractError> {
    if length <= maximum {
        Ok(())
    } else {
        Err(ContractError::InvalidRequest)
    }
}

pub fn proof(bytes: &[u8]) -> Result<(), ContractError> {
    if !bytes.is_empty() && bytes.len() <= MAX_PROOF_BYTES {
        Ok(())
    } else {
        Err(ContractError::InvalidRequest)
    }
}

pub fn request_bytes(bytes: &[u8]) -> Result<(), ContractError> {
    if !bytes.is_empty() && bytes.len() <= MAX_REQUEST_BYTES {
        Ok(())
    } else {
        Err(ContractError::InvalidRequest)
    }
}

pub fn event_bytes(bytes: &[u8]) -> Result<(), ContractError> {
    if !bytes.is_empty() && bytes.len() <= MAX_EVENT_BYTES {
        Ok(())
    } else {
        Err(ContractError::InvalidRequest)
    }
}
