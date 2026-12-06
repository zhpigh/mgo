//! Production authenticated-encryption provider: RFC 8439 ChaCha20-Poly1305.
//!
//! The provider is the RustCrypto `chacha20poly1305` crate (version 0.10.1,
//! `Apache-2.0 OR MIT`). See the parent module documentation for why it was
//! chosen. It is consumed as a normal dependency; no third-party source is
//! copied into this tree.
//!
//! Wire layout produced by [`CryptoProvider::seal`]:
//!
//! ```text
//! generation (8 bytes, big endian) || nonce (12 bytes) || ciphertext+tag
//! ```
//!
//! The generation is also passed as associated data, so it is authenticated.
//! Every seal samples a fresh 96-bit nonce from the operating-system RNG; a
//! 96-bit nonce collision is the standard birthday bound for this construction.
use chacha20poly1305::aead::{Aead, AeadCore, KeyInit, OsRng, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Nonce};

use super::{CryptoProvider, TransportError};
use crate::pairing::MockKey;

const GENERATION_BYTES: usize = 8;
const NONCE_BYTES: usize = 12;
const TAG_BYTES: usize = 16;
const MIN_CIPHERTEXT_BYTES: usize = GENERATION_BYTES + NONCE_BYTES + TAG_BYTES;

/// Production provider. Zero-sized: it holds no key or counter state because
/// the key arrives with each call and the nonce is sampled per seal.
#[derive(Clone, Copy, Debug, Default)]
pub struct ChaCha20Poly1305Crypto;

impl ChaCha20Poly1305Crypto {
    pub const fn new() -> Self {
        Self
    }

    fn cipher(key: &MockKey) -> Result<ChaCha20Poly1305, TransportError> {
        ChaCha20Poly1305::new_from_slice(key.bytes())
            .map_err(|_| TransportError::CiphertextMalformed)
    }
}

impl CryptoProvider for ChaCha20Poly1305Crypto {
    fn seal(&self, key: &MockKey, generation: u64, plaintext: &[u8]) -> Vec<u8> {
        let Ok(cipher) = Self::cipher(key) else {
            return Vec::new();
        };
        let nonce = ChaCha20Poly1305::generate_nonce(&mut OsRng);
        let generation_bytes = generation.to_be_bytes();
        let Ok(ciphertext) = cipher.encrypt(
            &nonce,
            Payload {
                msg: plaintext,
                aad: &generation_bytes,
            },
        ) else {
            // Allocating AEAD output for a Vec cannot fail in practice. If it
            // ever did, return an empty buffer; `open` rejects it as malformed
            // rather than silently producing a usable frame.
            return Vec::new();
        };
        let mut out = Vec::with_capacity(GENERATION_BYTES + NONCE_BYTES + ciphertext.len());
        out.extend_from_slice(&generation_bytes);
        out.extend_from_slice(nonce.as_slice());
        out.extend_from_slice(&ciphertext);
        out
    }

    fn open(
        &self,
        key: &MockKey,
        generation: u64,
        ciphertext: &[u8],
    ) -> Result<Vec<u8>, TransportError> {
        if ciphertext.len() < GENERATION_BYTES {
            return Err(TransportError::CiphertextMalformed);
        }
        let header: &[u8; GENERATION_BYTES] = ciphertext
            .get(..GENERATION_BYTES)
            .and_then(|slice| slice.try_into().ok())
            .ok_or(TransportError::CiphertextMalformed)?;
        if u64::from_be_bytes(*header) != generation {
            return Err(TransportError::KeyGenerationMismatch);
        }
        if ciphertext.len() < MIN_CIPHERTEXT_BYTES {
            return Err(TransportError::CiphertextMalformed);
        }
        let nonce = Nonce::from_slice(
            ciphertext
                .get(GENERATION_BYTES..GENERATION_BYTES + NONCE_BYTES)
                .ok_or(TransportError::CiphertextMalformed)?,
        );
        let body = ciphertext
            .get(GENERATION_BYTES + NONCE_BYTES..)
            .ok_or(TransportError::CiphertextMalformed)?;
        let cipher = Self::cipher(key)?;
        let generation_bytes = generation.to_be_bytes();
        cipher
            .decrypt(
                nonce,
                Payload {
                    msg: body,
                    aad: &generation_bytes,
                },
            )
            .map_err(|_| TransportError::AuthenticationFailed)
    }
}
