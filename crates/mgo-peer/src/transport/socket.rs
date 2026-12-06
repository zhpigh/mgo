//! Real loopback socket transport.
//!
//! [`SocketListener`] always binds `127.0.0.1:0`. There is deliberately no API
//! that accepts a bind address: an approved binding cannot be used to expose a
//! listener on another interface. [`SocketTransport::connect`] likewise refuses
//! a non-loopback target before it calls `TcpStream::connect`.
//!
//! # Wire framing
//!
//! Every frame is `u32` big-endian body length followed by exactly that many
//! body bytes:
//!
//! ```text
//! body := pairing_id_len (u16) || pairing_id (UTF-8) ||
//!         generation (u64, big endian) ||
//!         ciphertext_len (u32) || ciphertext
//! ```
//!
//! A zero or oversized length prefix, a body shorter than the fixed fields, a
//! trailing byte, or an EOF in the middle of a body is
//! [`TransportError::FrameMalformed`]. A clean EOF at a frame boundary is
//! `Ok(None)`. A frame is never returned partially.
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::time::Duration;

#[cfg(test)]
use std::sync::atomic::{AtomicUsize, Ordering};

use super::{Binding, BindingPolicy, PeerTransport, SealedFrame, TransportError};

const LENGTH_PREFIX_BYTES: usize = 4;
const PAIRING_ID_BYTES: usize = 2;
const GENERATION_BYTES: usize = 8;
const CIPHERTEXT_LENGTH_BYTES: usize = 4;
const MIN_FRAME_BODY_BYTES: usize = PAIRING_ID_BYTES + GENERATION_BYTES + CIPHERTEXT_LENGTH_BYTES;
const MAX_FRAME_BODY_BYTES: usize = 8 * 1024 * 1024;
const PAIRING_ID_MAX_BYTES: usize = u16::MAX as usize;

#[cfg(test)]
static BIND_ATTEMPTS: AtomicUsize = AtomicUsize::new(0);
#[cfg(test)]
static CONNECT_ATTEMPTS: AtomicUsize = AtomicUsize::new(0);

#[cfg(test)]
pub(crate) fn bind_attempts() -> usize {
    BIND_ATTEMPTS.load(Ordering::SeqCst)
}

#[cfg(test)]
pub(crate) fn connect_attempts() -> usize {
    CONNECT_ATTEMPTS.load(Ordering::SeqCst)
}

/// A loopback-only listener. `accept` yields a [`SocketTransport`] carrying
/// the listener's approved binding.
pub struct SocketListener {
    binding: Binding,
    listener: TcpListener,
}

impl SocketListener {
    /// Authorize the binding, then bind `127.0.0.1:0`.
    ///
    /// The policy check runs first, so an unapproved binding is refused with
    /// [`TransportError::UnsupportedBinding`] without opening a socket.
    pub fn bind(binding: Binding, policy: &BindingPolicy) -> Result<Self, TransportError> {
        policy.approves(&binding)?;
        #[cfg(test)]
        BIND_ATTEMPTS.fetch_add(1, Ordering::SeqCst);
        let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .map_err(|_| TransportError::Disconnected)?;
        Ok(Self { binding, listener })
    }

    pub fn binding(&self) -> &Binding {
        &self.binding
    }

    pub fn local_addr(&self) -> Result<SocketAddr, TransportError> {
        self.listener
            .local_addr()
            .map_err(|_| TransportError::Disconnected)
    }

    pub fn accept(&self) -> Result<SocketTransport, TransportError> {
        let (stream, _) = self
            .listener
            .accept()
            .map_err(|_| TransportError::Disconnected)?;
        stream
            .set_nodelay(true)
            .map_err(|_| TransportError::Disconnected)?;
        Ok(SocketTransport {
            binding: self.binding.clone(),
            stream,
        })
    }
}

/// A connected loopback socket that moves [`SealedFrame`]s.
pub struct SocketTransport {
    binding: Binding,
    stream: TcpStream,
}

impl SocketTransport {
    /// Authorize the binding and require a loopback target before connecting.
    ///
    /// An unapproved binding or a non-loopback address returns
    /// [`TransportError::UnsupportedBinding`] before any connection attempt.
    pub fn connect(
        binding: Binding,
        policy: &BindingPolicy,
        addr: SocketAddr,
    ) -> Result<Self, TransportError> {
        policy.approves(&binding)?;
        if !addr.ip().is_loopback() {
            return Err(TransportError::UnsupportedBinding);
        }
        #[cfg(test)]
        CONNECT_ATTEMPTS.fetch_add(1, Ordering::SeqCst);
        let stream = TcpStream::connect(addr).map_err(|_| TransportError::Disconnected)?;
        stream
            .set_nodelay(true)
            .map_err(|_| TransportError::Disconnected)?;
        Ok(Self { binding, stream })
    }

    pub fn set_read_timeout(&self, timeout: Option<Duration>) -> Result<(), TransportError> {
        self.stream
            .set_read_timeout(timeout)
            .map_err(|_| TransportError::Disconnected)
    }

    pub fn set_write_timeout(&self, timeout: Option<Duration>) -> Result<(), TransportError> {
        self.stream
            .set_write_timeout(timeout)
            .map_err(|_| TransportError::Disconnected)
    }

    pub fn peer_addr(&self) -> Result<SocketAddr, TransportError> {
        self.stream
            .peer_addr()
            .map_err(|_| TransportError::Disconnected)
    }
}

impl PeerTransport for SocketTransport {
    fn binding(&self) -> &Binding {
        &self.binding
    }

    fn send(&mut self, frame: SealedFrame) -> Result<(), TransportError> {
        write_frame(&mut self.stream, &frame)
    }

    fn receive(&mut self) -> Result<Option<SealedFrame>, TransportError> {
        match read_frame_body(&mut self.stream)? {
            Some(body) => decode_frame(&body).map(Some),
            None => Ok(None),
        }
    }
}

fn encode_frame(frame: &SealedFrame) -> Result<Vec<u8>, TransportError> {
    let pairing_id = frame.pairing_id.as_bytes();
    if pairing_id.is_empty() || pairing_id.len() > PAIRING_ID_MAX_BYTES {
        return Err(TransportError::FrameMalformed);
    }
    let body_len = PAIRING_ID_BYTES
        + pairing_id.len()
        + GENERATION_BYTES
        + CIPHERTEXT_LENGTH_BYTES
        + frame.ciphertext.len();
    if body_len > MAX_FRAME_BODY_BYTES {
        return Err(TransportError::FrameMalformed);
    }
    let mut body = Vec::with_capacity(body_len);
    body.extend_from_slice(&(pairing_id.len() as u16).to_be_bytes());
    body.extend_from_slice(pairing_id);
    body.extend_from_slice(&frame.generation.to_be_bytes());
    body.extend_from_slice(&(frame.ciphertext.len() as u32).to_be_bytes());
    body.extend_from_slice(&frame.ciphertext);
    Ok(body)
}

fn decode_frame(body: &[u8]) -> Result<SealedFrame, TransportError> {
    let mut cursor = 0usize;
    let pairing_id_len = u16::from_be_bytes(read_array(body, &mut cursor)?) as usize;
    if pairing_id_len == 0 {
        return Err(TransportError::FrameMalformed);
    }
    let pairing_id = std::str::from_utf8(read_slice(body, &mut cursor, pairing_id_len)?)
        .map_err(|_| TransportError::FrameMalformed)?
        .to_string();
    let generation = u64::from_be_bytes(read_array(body, &mut cursor)?);
    let ciphertext_len = u32::from_be_bytes(read_array(body, &mut cursor)?) as usize;
    let ciphertext = read_slice(body, &mut cursor, ciphertext_len)?.to_vec();
    if cursor != body.len() {
        return Err(TransportError::FrameMalformed);
    }
    Ok(SealedFrame {
        pairing_id,
        generation,
        ciphertext,
    })
}

fn read_array<const N: usize>(body: &[u8], cursor: &mut usize) -> Result<[u8; N], TransportError> {
    read_slice(body, cursor, N)?
        .try_into()
        .map_err(|_| TransportError::FrameMalformed)
}

fn read_slice<'a>(
    body: &'a [u8],
    cursor: &mut usize,
    len: usize,
) -> Result<&'a [u8], TransportError> {
    let end = cursor
        .checked_add(len)
        .ok_or(TransportError::FrameMalformed)?;
    let slice = body
        .get(*cursor..end)
        .ok_or(TransportError::FrameMalformed)?;
    *cursor = end;
    Ok(slice)
}

fn write_frame(stream: &mut TcpStream, frame: &SealedFrame) -> Result<(), TransportError> {
    let body = encode_frame(frame)?;
    let length = u32::try_from(body.len()).map_err(|_| TransportError::FrameMalformed)?;
    stream
        .write_all(&length.to_be_bytes())
        .map_err(|_| TransportError::Disconnected)?;
    stream
        .write_all(&body)
        .map_err(|_| TransportError::Disconnected)?;
    stream.flush().map_err(|_| TransportError::Disconnected)
}

fn read_frame_body(stream: &mut TcpStream) -> Result<Option<Vec<u8>>, TransportError> {
    let mut prefix = [0u8; LENGTH_PREFIX_BYTES];
    let mut filled = 0usize;
    while filled < prefix.len() {
        match stream.read(&mut prefix[filled..]) {
            // A clean EOF is only clean at a frame boundary.
            Ok(0) if filled == 0 => return Ok(None),
            Ok(0) => return Err(TransportError::FrameMalformed),
            Ok(read) => filled += read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return Err(TransportError::Disconnected),
        }
    }
    let body_len = u32::from_be_bytes(prefix) as usize;
    if !(MIN_FRAME_BODY_BYTES..=MAX_FRAME_BODY_BYTES).contains(&body_len) {
        return Err(TransportError::FrameMalformed);
    }
    let mut body = vec![0u8; body_len];
    match stream.read_exact(&mut body) {
        Ok(()) => Ok(Some(body)),
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => {
            Err(TransportError::FrameMalformed)
        }
        Err(_) => Err(TransportError::Disconnected),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(pairing_id: &str, generation: u64, ciphertext: &[u8]) -> SealedFrame {
        SealedFrame {
            pairing_id: pairing_id.into(),
            generation,
            ciphertext: ciphertext.to_vec(),
        }
    }

    #[test]
    fn frame_body_round_trips_exactly() {
        let original = frame("pair-1", 7, b"ciphertext bytes");
        let body = encode_frame(&original).unwrap();
        assert_eq!(decode_frame(&body).unwrap(), original);
    }

    #[test]
    fn trailing_bytes_and_empty_pairing_id_are_malformed() {
        let body = encode_frame(&frame("pair-1", 1, b"x")).unwrap();
        let mut trailing = body.clone();
        trailing.push(0);
        assert_eq!(decode_frame(&trailing), Err(TransportError::FrameMalformed));

        let mut empty_id = body;
        empty_id[0] = 0;
        empty_id[1] = 0;
        assert_eq!(decode_frame(&empty_id), Err(TransportError::FrameMalformed));
    }

    #[test]
    fn short_body_and_non_utf8_pairing_id_are_malformed() {
        assert_eq!(
            decode_frame(&[0u8; MIN_FRAME_BODY_BYTES - 1]),
            Err(TransportError::FrameMalformed)
        );

        let mut body = encode_frame(&frame("pair-1", 1, b"x")).unwrap();
        body[2] = 0xff;
        assert_eq!(decode_frame(&body), Err(TransportError::FrameMalformed));
    }
}
