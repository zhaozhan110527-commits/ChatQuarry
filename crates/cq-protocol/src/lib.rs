//! Zero-SQLite local IPC protocol, Chrome Native Messaging framing, and mutual
//! HMAC-SHA256 challenge-response authentication shared between `cq-native-host`,
//! `chatquarry-desktop`, and `cq-core` (FRAMEWORK_V2 §7).
//!
//! Security boundaries:
//! - Strictly zero database or `.cq-keys` dependencies.
//! - Length-prefixed frames strictly capped at `MAX_FRAME_BYTES` (256 KiB).
//! - Reassembled web-capture events strictly capped at `MAX_EVENT_BYTES` (8 MiB).
//! - Mutual HMAC-SHA256 challenge-response over a per-session random 256-bit token
//!   stored with owner-only permissions in sibling `.cq-runtime/`.
//! - Write-only / non-sensitive metadata IPC surface: NO general DB read, search,
//!   export, delete, or backup/restore operations.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use fs2::FileExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;
use uuid::Uuid;

/// Wire protocol version negotiated during mutual handshake.
pub const IPC_PROTOCOL_VERSION: u32 = 1;

/// Chrome/Edge Native Messaging host name (`allowed_origins` bound).
pub const NATIVE_HOST_NAME: &str = "app.chatquarry.native_host";

/// Maximum single length-prefixed wire frame (FRAMEWORK_V2 §7: 256 KiB).
pub const MAX_FRAME_BYTES: usize = 256 * 1024;

/// Maximum reassembled single capture event JSON payload (FRAMEWORK_V2 §7: 8 MiB).
pub const MAX_EVENT_BYTES: usize = 8 * 1024 * 1024;

/// Maximum number of chunks allowed per capture event.
pub const MAX_CHUNK_COUNT: u32 = 64;

/// Maximum raw bytes per chunk before base64 encoding (~180 KiB -> ~240 KiB base64 < 256 KiB frame).
pub const MAX_RAW_CHUNK_BYTES: usize = 180 * 1024;

/// Sibling directory name (next to `vault/`) holding runtime IPC socket/endpoint and session token.
pub const RUNTIME_DIRNAME: &str = ".cq-runtime";

/// Unix domain socket filename inside `.cq-runtime/`.
pub const IPC_SOCKET_FILENAME: &str = "ipc.sock";

/// Windows Named Pipe endpoint metadata filename inside `.cq-runtime/`.
pub const IPC_ENDPOINT_FILENAME: &str = "ipc.endpoint";

/// Owner-only per-session random 256-bit auth token filename inside `.cq-runtime/`.
pub const IPC_TOKEN_FILENAME: &str = "ipc.token";

/// Exclusive runtime directory lock filename preventing multi-instance socket/token clobbering.
pub const IPC_LOCK_FILENAME: &str = "ipc.lock";

#[derive(Debug, Error)]
pub enum ProtocolError {
    #[error("frame exceeds 256 KiB limit")]
    FrameTooLarge,
    #[error("empty wire frame")]
    EmptyFrame,
    #[error("unexpected EOF on IPC channel")]
    UnexpectedEof,
    #[error("malformed JSON protocol message")]
    MalformedMessage,
    #[error("unsupported protocol version")]
    UnsupportedVersion,
    #[error("IPC mutual authentication failed")]
    AuthFailed,
    #[error("ChatQuarry desktop is not running or local IPC is unavailable")]
    DesktopNotRunning,
    #[error("another ChatQuarry IPC listener already owns this runtime directory")]
    AlreadyInUse,
    #[error("IPC operation exceeded deadline or server is shutting down")]
    Timeout,
    #[error("OS cryptographic random number generator failed")]
    RngFailed,
    #[error("IPC runtime permission or ownership violation: {0}")]
    PermissionViolation(&'static str),
    #[error("symlink rejected on runtime IPC path")]
    SymlinkRejected,
    #[error("invalid input: {0}")]
    InvalidInput(&'static str),
    #[error("I/O error during {context}: {kind}")]
    Io {
        kind: io::ErrorKind,
        context: &'static str,
    },
}

impl ProtocolError {
    pub fn from_io(err: &io::Error, context: &'static str) -> Self {
        Self::Io {
            kind: err.kind(),
            context,
        }
    }

    pub fn code(&self) -> &'static str {
        match self {
            Self::FrameTooLarge => "frame_too_large",
            Self::EmptyFrame => "empty_frame",
            Self::UnexpectedEof => "ipc_eof",
            Self::MalformedMessage => "malformed_protocol_message",
            Self::UnsupportedVersion => "unsupported_protocol_version",
            Self::AuthFailed => "ipc_auth_failed",
            Self::DesktopNotRunning => "desktop_not_running",
            Self::AlreadyInUse => "ipc_already_in_use",
            Self::Timeout => "ipc_timeout",
            Self::RngFailed => "ipc_rng_failed",
            Self::PermissionViolation(_) => "ipc_permission_violation",
            Self::SymlinkRejected => "symlink_rejected",
            Self::InvalidInput(_) => "invalid_input",
            Self::Io { .. } => "ipc_io_error",
        }
    }
}

/// Non-sensitive account scope summary returned to extension popup for explicit user selection.
/// Never includes `account_tag`, emails, or conversation titles.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IpcScopeSummary {
    pub id: String,
    pub platform: String,
    pub display_name: String,
}

/// Structured result of committing a browser web capture into `cq-core`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebCaptureReport {
    /// One of `"committed"`, `"duplicate_event"`, or `"blocked_by_deletion_marker"`.
    pub status: String,
    pub event_id: String,
    pub platform: String,
    pub scope_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conv_id: Option<String>,
    pub inserted_conversations: usize,
    pub updated_conversations: usize,
    pub skipped_conversations: usize,
    pub inserted_messages: usize,
    pub updated_messages: usize,
    pub skipped_messages: usize,
    pub conflict_revisions: usize,
    pub warning_codes: Vec<String>,
}

/// Mutual authentication handshake frames exchanged before any IPC request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "stage", rename_all = "snake_case")]
pub enum HandshakeFrame {
    HelloChallenge {
        protocol_version: u32,
        server_nonce: String,
    },
    HelloAuth {
        protocol_version: u32,
        client_nonce: String,
        client_mac: String,
    },
    HelloAck {
        protocol_version: u32,
        app_version: String,
        server_mac: String,
    },
    HelloReject {
        code: String,
        message: String,
    },
}

/// Allowlisted requests accepted over Chrome Native Messaging and Desktop Local IPC.
/// Deliberately excludes all general vault read, search, export, delete, and backup/restore ops.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum IpcRequest {
    Ping,
    CreateDefaultScope {
        platform: String,
        display_name: String,
        user_confirmed: bool,
    },
    SaveWebCaptureChunk {
        event_id: String,
        scope_id: String,
        chunk_index: u32,
        chunk_total: u32,
        payload_sha256: String,
        chunk_base64: String,
    },
}

/// Structured responses returned over Desktop Local IPC and Chrome Native Messaging.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum IpcResponse {
    Pong {
        protocol_version: u32,
        app_version: String,
        vault_ready: bool,
        scopes: Vec<IpcScopeSummary>,
    },
    ScopeCreated {
        scope: IpcScopeSummary,
    },
    ChunkAck {
        event_id: String,
        chunk_index: u32,
        chunk_total: u32,
    },
    SaveCommitted {
        report: WebCaptureReport,
    },
    Error {
        code: String,
        message: String,
    },
}

/// Standard RFC 2104 HMAC-SHA256.
pub fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    const BLOCK: usize = 64;
    let mut k_block = [0u8; BLOCK];
    if key.len() > BLOCK {
        let h = Sha256::digest(key);
        k_block[..32].copy_from_slice(&h);
    } else {
        k_block[..key.len()].copy_from_slice(key);
    }

    let mut ipad = [0x36u8; BLOCK];
    let mut opad = [0x5cu8; BLOCK];
    for i in 0..BLOCK {
        ipad[i] ^= k_block[i];
        opad[i] ^= k_block[i];
    }

    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(msg);
    let inner_digest = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_digest);
    let out = outer.finalize();

    for b in &mut k_block {
        unsafe { std::ptr::write_volatile(b, 0) };
    }
    for b in &mut ipad {
        unsafe { std::ptr::write_volatile(b, 0) };
    }
    for b in &mut opad {
        unsafe { std::ptr::write_volatile(b, 0) };
    }

    let mut arr = [0u8; 32];
    arr.copy_from_slice(&out);
    arr
}

/// Constant-time equality check for HMAC verification.
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

pub fn hex_encode_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

pub fn sha256_hex(data: &[u8]) -> String {
    hex_encode_lower(&Sha256::digest(data))
}

pub fn hex_decode_32(hex: &str) -> Result<[u8; 32], ProtocolError> {
    let trimmed = hex.trim();
    if trimmed.len() != 64 {
        return Err(ProtocolError::AuthFailed);
    }
    let bytes = trimmed.as_bytes();
    let mut out = [0u8; 32];
    for i in 0..32 {
        let hi = from_hex_nibble(bytes[i * 2]).ok_or(ProtocolError::AuthFailed)?;
        let lo = from_hex_nibble(bytes[i * 2 + 1]).ok_or(ProtocolError::AuthFailed)?;
        out[i] = (hi << 4) | lo;
    }
    Ok(out)
}

fn from_hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Generates 32 uniform random bytes directly from the OS CSPRNG (`getrandom`).
/// Fails closed with `ProtocolError::RngFailed` if the OS RNG is unavailable (R2-N02).
pub fn generate_random_32() -> Result<[u8; 32], ProtocolError> {
    let mut out = [0u8; 32];
    getrandom::fill(&mut out).map_err(|_| ProtocolError::RngFailed)?;
    Ok(out)
}

fn append_len_framed(buf: &mut Vec<u8>, s: &str) {
    buf.extend_from_slice(&(s.len() as u64).to_le_bytes());
    buf.extend_from_slice(s.as_bytes());
}

/// Computes domain-separated mutual-authentication HMAC tags for client->server or server->client.
pub fn compute_handshake_mac(
    session_token: &[u8; 32],
    direction_domain: &str,
    protocol_version: u32,
    server_nonce: &str,
    client_nonce: &str,
) -> String {
    let mut msg = Vec::with_capacity(128 + server_nonce.len() + client_nonce.len());
    append_len_framed(&mut msg, direction_domain);
    msg.extend_from_slice(&protocol_version.to_le_bytes());
    append_len_framed(&mut msg, server_nonce);
    append_len_framed(&mut msg, client_nonce);
    hex_encode_lower(&hmac_sha256(session_token, &msg))
}

pub const HANDSHAKE_DOMAIN_C2S: &str = "cq-ipc-c2s-v1";
pub const HANDSHAKE_DOMAIN_S2C: &str = "cq-ipc-s2c-v1";

/// Reads a 4-byte little-endian length-prefixed UTF-8 JSON frame (Chrome Native Messaging wire format).
/// Returns `Ok(None)` cleanly on EOF before the 4-byte header.
pub fn read_wire_frame<R: Read>(reader: &mut R) -> Result<Option<Vec<u8>>, ProtocolError> {
    let mut len_buf = [0u8; 4];
    let mut read_so_far = 0usize;
    while read_so_far < 4 {
        match reader.read(&mut len_buf[read_so_far..]) {
            Ok(0) => {
                if read_so_far == 0 {
                    return Ok(None);
                }
                return Err(ProtocolError::UnexpectedEof);
            }
            Ok(n) => read_so_far += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(ProtocolError::from_io(&e, "read_frame_len")),
        }
    }

    let len = u32::from_le_bytes(len_buf) as usize;
    if len == 0 {
        return Err(ProtocolError::EmptyFrame);
    }
    if len > MAX_FRAME_BYTES {
        return Err(ProtocolError::FrameTooLarge);
    }

    let mut payload = vec![0u8; len];
    reader.read_exact(&mut payload).map_err(|e| {
        if e.kind() == io::ErrorKind::UnexpectedEof {
            ProtocolError::UnexpectedEof
        } else {
            ProtocolError::from_io(&e, "read_frame_body")
        }
    })?;
    Ok(Some(payload))
}

/// Writes a 4-byte little-endian length-prefixed JSON frame, rejecting frames above `MAX_FRAME_BYTES`.
pub fn write_wire_frame<W: Write, T: Serialize>(
    writer: &mut W,
    value: &T,
) -> Result<(), ProtocolError> {
    let bytes = serde_json::to_vec(value).map_err(|_| ProtocolError::MalformedMessage)?;
    if bytes.is_empty() {
        return Err(ProtocolError::EmptyFrame);
    }
    if bytes.len() > MAX_FRAME_BYTES {
        return Err(ProtocolError::FrameTooLarge);
    }
    let len_le = (bytes.len() as u32).to_le_bytes();
    writer
        .write_all(&len_le)
        .map_err(|e| ProtocolError::from_io(&e, "write_frame_len"))?;
    writer
        .write_all(&bytes)
        .map_err(|e| ProtocolError::from_io(&e, "write_frame_body"))?;
    writer
        .flush()
        .map_err(|e| ProtocolError::from_io(&e, "flush_frame"))?;
    Ok(())
}

/// Reads and deserializes a length-prefixed JSON message, returning `Ok(None)` on clean EOF.
pub fn read_json_frame<R: Read, T: for<'de> Deserialize<'de>>(
    reader: &mut R,
) -> Result<Option<T>, ProtocolError> {
    let Some(bytes) = read_wire_frame(reader)? else {
        return Ok(None);
    };
    let parsed = serde_json::from_slice(&bytes).map_err(|_| ProtocolError::MalformedMessage)?;
    Ok(Some(parsed))
}

fn read_exact_bounded<R: Read>(
    reader: &mut R,
    buf: &mut [u8],
    allow_eof_at_zero: bool,
    deadline: Instant,
    shutdown: &AtomicBool,
) -> Result<bool, ProtocolError> {
    let mut read_so_far = 0usize;
    while read_so_far < buf.len() {
        if shutdown.load(Ordering::SeqCst) || Instant::now() >= deadline {
            return Err(ProtocolError::Timeout);
        }
        match reader.read(&mut buf[read_so_far..]) {
            Ok(0) => {
                if allow_eof_at_zero && read_so_far == 0 {
                    return Ok(false);
                }
                return Err(ProtocolError::UnexpectedEof);
            }
            Ok(n) => read_so_far += n,
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) =>
            {
                if shutdown.load(Ordering::SeqCst) || Instant::now() >= deadline {
                    return Err(ProtocolError::Timeout);
                }
                continue;
            }
            Err(e) => return Err(ProtocolError::from_io(&e, "read_bounded_frame")),
        }
    }
    Ok(true)
}

/// Reads one length-prefixed frame with an absolute wall-clock `deadline` and cancellable `shutdown`
/// flag (mitigating slowloris partial-frame stalls and shutdown hangs, EXT-B06).
pub fn read_wire_frame_bounded<R: Read>(
    reader: &mut R,
    deadline: Instant,
    shutdown: &AtomicBool,
) -> Result<Option<Vec<u8>>, ProtocolError> {
    let mut len_buf = [0u8; 4];
    if !read_exact_bounded(reader, &mut len_buf, true, deadline, shutdown)? {
        return Ok(None);
    }
    let frame_len = u32::from_le_bytes(len_buf) as usize;
    if frame_len == 0 {
        return Err(ProtocolError::EmptyFrame);
    }
    if frame_len > MAX_FRAME_BYTES {
        return Err(ProtocolError::FrameTooLarge);
    }
    let mut payload = vec![0u8; frame_len];
    read_exact_bounded(reader, &mut payload, false, deadline, shutdown)?;
    Ok(Some(payload))
}

/// Reads and deserializes one JSON frame within an absolute `deadline` and cancellable `shutdown`.
pub fn read_json_frame_bounded<R: Read, T: for<'de> Deserialize<'de>>(
    reader: &mut R,
    deadline: Instant,
    shutdown: &AtomicBool,
) -> Result<Option<T>, ProtocolError> {
    let Some(bytes) = read_wire_frame_bounded(reader, deadline, shutdown)? else {
        return Ok(None);
    };
    let parsed = serde_json::from_slice(&bytes).map_err(|_| ProtocolError::MalformedMessage)?;
    Ok(Some(parsed))
}

/// Platform-agnostic IPC transport supporting absolute deadlines and fast cancellable shutdown
/// on BOTH reads and writes (`UnixStream` with 200ms slice timeouts on Unix;
/// `WindowsOverlappedPipe` with overlapped wait-after-cancel I/O on Windows, R2-04).
pub trait BoundedIpcStream {
    fn read_exact_bounded_ipc(
        &mut self,
        buf: &mut [u8],
        allow_eof_at_zero: bool,
        deadline: Instant,
        shutdown: &AtomicBool,
    ) -> Result<bool, ProtocolError>;

    fn write_all_bounded_ipc(
        &mut self,
        buf: &[u8],
        deadline: Instant,
        shutdown: &AtomicBool,
    ) -> Result<(), ProtocolError>;
}

#[cfg(unix)]
impl BoundedIpcStream for std::os::unix::net::UnixStream {
    fn read_exact_bounded_ipc(
        &mut self,
        buf: &mut [u8],
        allow_eof_at_zero: bool,
        deadline: Instant,
        shutdown: &AtomicBool,
    ) -> Result<bool, ProtocolError> {
        read_exact_bounded(self, buf, allow_eof_at_zero, deadline, shutdown)
    }

    fn write_all_bounded_ipc(
        &mut self,
        buf: &[u8],
        deadline: Instant,
        shutdown: &AtomicBool,
    ) -> Result<(), ProtocolError> {
        let mut written = 0usize;
        while written < buf.len() {
            if shutdown.load(Ordering::SeqCst) || Instant::now() >= deadline {
                return Err(ProtocolError::Timeout);
            }
            match self.write(&buf[written..]) {
                Ok(0) => return Err(ProtocolError::UnexpectedEof),
                Ok(n) => written += n,
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock
                            | io::ErrorKind::TimedOut
                            | io::ErrorKind::Interrupted
                    ) =>
                {
                    if shutdown.load(Ordering::SeqCst) || Instant::now() >= deadline {
                        return Err(ProtocolError::Timeout);
                    }
                    continue;
                }
                Err(e) => return Err(ProtocolError::from_io(&e, "write_bounded_ipc_frame")),
            }
        }
        Ok(())
    }
}

/// Writes one length-prefixed JSON frame over a `BoundedIpcStream` honoring `deadline` & `shutdown`.
pub fn write_wire_frame_stream<S: BoundedIpcStream, T: Serialize>(
    stream: &mut S,
    value: &T,
    deadline: Instant,
    shutdown: &AtomicBool,
) -> Result<(), ProtocolError> {
    let bytes = serde_json::to_vec(value).map_err(|_| ProtocolError::MalformedMessage)?;
    if bytes.is_empty() {
        return Err(ProtocolError::EmptyFrame);
    }
    if bytes.len() > MAX_FRAME_BYTES {
        return Err(ProtocolError::FrameTooLarge);
    }
    let mut framed = Vec::with_capacity(4 + bytes.len());
    framed.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
    framed.extend_from_slice(&bytes);
    stream.write_all_bounded_ipc(&framed, deadline, shutdown)
}

/// Reads one length-prefixed wire frame over a `BoundedIpcStream` honoring `deadline` & `shutdown`.
pub fn read_wire_frame_stream<S: BoundedIpcStream>(
    stream: &mut S,
    deadline: Instant,
    shutdown: &AtomicBool,
) -> Result<Option<Vec<u8>>, ProtocolError> {
    let mut len_buf = [0u8; 4];
    if !stream.read_exact_bounded_ipc(&mut len_buf, true, deadline, shutdown)? {
        return Ok(None);
    }
    let frame_len = u32::from_le_bytes(len_buf) as usize;
    if frame_len == 0 {
        return Err(ProtocolError::EmptyFrame);
    }
    if frame_len > MAX_FRAME_BYTES {
        return Err(ProtocolError::FrameTooLarge);
    }
    let mut payload = vec![0u8; frame_len];
    stream.read_exact_bounded_ipc(&mut payload, false, deadline, shutdown)?;
    Ok(Some(payload))
}

/// Reads and deserializes one JSON frame over a `BoundedIpcStream`.
pub fn read_json_frame_stream<S: BoundedIpcStream, T: for<'de> Deserialize<'de>>(
    stream: &mut S,
    deadline: Instant,
    shutdown: &AtomicBool,
) -> Result<Option<T>, ProtocolError> {
    let Some(bytes) = read_wire_frame_stream(stream, deadline, shutdown)? else {
        return Ok(None);
    };
    let parsed = serde_json::from_slice(&bytes).map_err(|_| ProtocolError::MalformedMessage)?;
    Ok(Some(parsed))
}

/// Strict standard base64 decoder (zero external crate dependency; rejects invalid chars/padding).
pub fn decode_base64_strict(input: &str) -> Result<Vec<u8>, ProtocolError> {
    let bytes = input.as_bytes();
    let (chunks, remainder) = bytes.as_chunks::<4>();
    if !remainder.is_empty() {
        return Err(ProtocolError::InvalidInput("invalid base64 length"));
    }
    let mut out = Vec::with_capacity(chunks.len() * 3);
    for (chunk_idx, chunk) in chunks.iter().enumerate() {
        let is_last = chunk_idx + 1 == chunks.len();
        let a = b64_val(chunk[0]).ok_or(ProtocolError::InvalidInput("invalid base64 char"))?;
        let b = b64_val(chunk[1]).ok_or(ProtocolError::InvalidInput("invalid base64 char"))?;
        let pad_c = chunk[2] == b'=';
        let pad_d = chunk[3] == b'=';
        if (pad_c || pad_d) && !is_last {
            return Err(ProtocolError::InvalidInput("misplaced base64 padding"));
        }
        if pad_c && !pad_d {
            return Err(ProtocolError::InvalidInput("invalid base64 padding"));
        }
        if pad_c && (b & 0x0f) != 0 {
            return Err(ProtocolError::InvalidInput("non-canonical base64 padding"));
        }
        out.push((a << 2) | (b >> 4));
        if !pad_c {
            let c = b64_val(chunk[2]).ok_or(ProtocolError::InvalidInput("invalid base64 char"))?;
            if pad_d && (c & 0x03) != 0 {
                return Err(ProtocolError::InvalidInput("non-canonical base64 padding"));
            }
            out.push((b << 4) | (c >> 2));
            if !pad_d {
                let d =
                    b64_val(chunk[3]).ok_or(ProtocolError::InvalidInput("invalid base64 char"))?;
                out.push((c << 6) | d);
            }
        }
    }
    Ok(out)
}

/// Standard base64 encoder (used in tests and framing helpers).
pub fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn b64_val(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// Resolves the sibling `.cq-runtime` directory for a given `vault_dir`.
///
/// - For the standard `.../vault` layout, uses sibling `.../.cq-runtime` matching `default_runtime_dir()`.
/// - For custom non-`vault` directory names (e.g., sibling test vaults `vault_a` and `vault_b`),
///   derives an isolated `.cq-runtime-<12hex>` sibling so separate vaults under the same parent
///   never overwrite each other's socket or token (EXT-B08).
pub fn runtime_dir_for_vault(vault_dir: &Path) -> Result<PathBuf, ProtocolError> {
    let parent = vault_dir
        .parent()
        .ok_or(ProtocolError::InvalidInput("vault_dir has no parent"))?;
    if vault_dir.file_name().and_then(|n| n.to_str()) == Some("vault") {
        Ok(parent.join(RUNTIME_DIRNAME))
    } else {
        let suffix = &sha256_hex(vault_dir.to_string_lossy().as_bytes())[..12];
        Ok(parent.join(format!("{RUNTIME_DIRNAME}-{suffix}")))
    }
}

/// Resolves the default OS local `.cq-runtime` directory matching `cq_core::default_vault_dir()`.
pub fn default_runtime_dir() -> Result<PathBuf, ProtocolError> {
    let base = directories::BaseDirs::new().ok_or(ProtocolError::Io {
        kind: io::ErrorKind::NotFound,
        context: "resolve_os_local_data_dir",
    })?;
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    let app_dir = base.data_local_dir().join("ChatQuarry");
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let app_dir = base.data_local_dir().join("chatquarry");
    Ok(app_dir.join(RUNTIME_DIRNAME))
}

pub fn reject_if_symlink(path: &Path) -> Result<(), ProtocolError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(ProtocolError::SymlinkRejected),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(ProtocolError::from_io(&e, "lstat_runtime_path")),
    }
}

pub fn set_private_dir_perms(path: &Path) -> Result<(), ProtocolError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))
            .map_err(|e| ProtocolError::from_io(&e, "chmod_runtime_dir"))?;
    }
    #[cfg(windows)]
    {
        apply_windows_owner_only_dacl(path)?;
    }
    let _ = path;
    Ok(())
}

pub fn set_private_file_perms(path: &Path) -> Result<(), ProtocolError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))
            .map_err(|e| ProtocolError::from_io(&e, "chmod_runtime_file"))?;
    }
    #[cfg(windows)]
    {
        apply_windows_owner_only_dacl(path)?;
    }
    let _ = path;
    Ok(())
}

/// Verifies that `runtime_dir` is a non-symlink real directory owned by the current user
/// with no group/other access bits on Unix (EXT-B08).
pub fn verify_runtime_dir_secure(runtime_dir: &Path) -> Result<(), ProtocolError> {
    if let Some(parent) = runtime_dir.parent() {
        reject_if_symlink(parent)?;
    }
    reject_if_symlink(runtime_dir)?;
    let meta = fs::symlink_metadata(runtime_dir)
        .map_err(|e| ProtocolError::from_io(&e, "stat_runtime_dir"))?;
    if !meta.file_type().is_dir() {
        return Err(ProtocolError::PermissionViolation(
            "runtime_dir is not a directory",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let my_uid = unsafe { libc::geteuid() };
        if meta.uid() != my_uid {
            return Err(ProtocolError::PermissionViolation(
                "runtime_dir is not owned by current user",
            ));
        }
        if (meta.mode() & 0o077) != 0 {
            return Err(ProtocolError::PermissionViolation(
                "runtime_dir permits group or world access",
            ));
        }
    }
    Ok(())
}

#[cfg(windows)]
fn apply_windows_owner_only_dacl(path: &Path) -> Result<(), ProtocolError> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{LocalFree, ERROR_SUCCESS};
    use windows_sys::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SetNamedSecurityInfoW, SE_FILE_OBJECT,
    };
    use windows_sys::Win32::Security::{
        GetSecurityDescriptorDacl, ACL, DACL_SECURITY_INFORMATION,
        PROTECTED_DACL_SECURITY_INFORMATION,
    };

    let wide_path: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let wide_sddl: Vec<u16> = OsStr::new("D:P(A;;GA;;;OW)")
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    let mut sd_ptr: *mut core::ffi::c_void = std::ptr::null_mut();
    let ok_sd = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            wide_sddl.as_ptr(),
            1,
            &mut sd_ptr,
            std::ptr::null_mut(),
        )
    };
    if ok_sd == 0 || sd_ptr.is_null() {
        return Err(ProtocolError::PermissionViolation(
            "failed_building_windows_file_dacl",
        ));
    }

    let mut dacl_present = 0;
    let mut dacl_defaulted = 0;
    let mut dacl_ptr: *mut ACL = std::ptr::null_mut();
    let ok_dacl = unsafe {
        GetSecurityDescriptorDacl(
            sd_ptr,
            &mut dacl_present,
            &mut dacl_ptr,
            &mut dacl_defaulted,
        )
    };
    if ok_dacl == 0 || dacl_present == 0 || dacl_ptr.is_null() {
        unsafe { LocalFree(sd_ptr) };
        return Err(ProtocolError::PermissionViolation(
            "failed_extracting_windows_file_dacl",
        ));
    }

    let status = unsafe {
        SetNamedSecurityInfoW(
            wide_path.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            dacl_ptr,
            std::ptr::null_mut(),
        )
    };
    unsafe { LocalFree(sd_ptr) };
    if status != ERROR_SUCCESS {
        return Err(ProtocolError::PermissionViolation(
            "failed_applying_windows_owner_only_dacl",
        ));
    }
    Ok(())
}

/// Writes the per-session 256-bit random auth token into `runtime_dir/ipc.token` with owner-only perms.
pub fn write_session_token(runtime_dir: &Path, token: &[u8; 32]) -> Result<PathBuf, ProtocolError> {
    reject_if_symlink(runtime_dir)?;
    fs::create_dir_all(runtime_dir)
        .map_err(|e| ProtocolError::from_io(&e, "create_runtime_dir"))?;
    reject_if_symlink(runtime_dir)?;
    set_private_dir_perms(runtime_dir)?;
    verify_runtime_dir_secure(runtime_dir)?;

    let token_path = runtime_dir.join(IPC_TOKEN_FILENAME);
    reject_if_symlink(&token_path)?;
    let tmp_path = runtime_dir.join(format!(".ipc.token.{}", Uuid::new_v4()));
    reject_if_symlink(&tmp_path)?;

    {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts
            .open(&tmp_path)
            .map_err(|e| ProtocolError::from_io(&e, "create_tmp_ipc_token"))?;
        #[cfg(windows)]
        apply_windows_owner_only_dacl(&tmp_path)?;
        f.write_all(hex_encode_lower(token).as_bytes())
            .map_err(|e| ProtocolError::from_io(&e, "write_ipc_token"))?;
        f.sync_all()
            .map_err(|e| ProtocolError::from_io(&e, "sync_ipc_token"))?;
    }
    fs::rename(&tmp_path, &token_path)
        .map_err(|e| ProtocolError::from_io(&e, "rename_ipc_token"))?;
    set_private_file_perms(&token_path)?;
    Ok(token_path)
}

/// Loads the active session token from `runtime_dir/ipc.token` using handle-based `fstat`
/// regular-file, owner, permission, and bounded-length checks (EXT-B08, EXT-N06).
pub fn read_session_token(runtime_dir: &Path) -> Result<[u8; 32], ProtocolError> {
    reject_if_symlink(runtime_dir)?;
    let token_path = runtime_dir.join(IPC_TOKEN_FILENAME);
    reject_if_symlink(&token_path)?;

    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }

    let f = opts.open(&token_path).map_err(|e| {
        if e.kind() == io::ErrorKind::NotFound {
            ProtocolError::DesktopNotRunning
        } else if e.raw_os_error() == Some(40) || e.raw_os_error() == Some(62) {
            ProtocolError::SymlinkRejected
        } else {
            ProtocolError::from_io(&e, "open_ipc_token")
        }
    })?;

    let meta = f
        .metadata()
        .map_err(|e| ProtocolError::from_io(&e, "fstat_ipc_token"))?;
    if !meta.file_type().is_file() {
        return Err(ProtocolError::PermissionViolation(
            "ipc.token is not a regular file",
        ));
    }
    if meta.len() > 128 {
        return Err(ProtocolError::AuthFailed);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let my_uid = unsafe { libc::geteuid() };
        if meta.uid() != my_uid {
            return Err(ProtocolError::PermissionViolation(
                "ipc.token is not owned by current user",
            ));
        }
        if (meta.mode() & 0o077) != 0 {
            return Err(ProtocolError::PermissionViolation(
                "ipc.token permits group or world access",
            ));
        }
    }

    let mut buf = Vec::with_capacity(64);
    f.take(129)
        .read_to_end(&mut buf)
        .map_err(|e| ProtocolError::from_io(&e, "read_ipc_token"))?;
    if buf.len() > 128 {
        return Err(ProtocolError::AuthFailed);
    }
    let text = std::str::from_utf8(&buf).map_err(|_| ProtocolError::AuthFailed)?;
    hex_decode_32(text)
}

/// Validates a Chrome/Edge extension ID (exactly 32 lowercase characters in `a..=p`).
pub fn is_valid_chromium_extension_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| (b'a'..=b'p').contains(&b))
}

/// Executes the server side of the mutual HMAC-SHA256 challenge-response handshake on a stream.
pub fn server_handshake<S: Read + Write>(
    stream: &mut S,
    session_token: &[u8; 32],
    app_version: &str,
) -> Result<(), ProtocolError> {
    let never_stop = AtomicBool::new(false);
    server_handshake_bounded(
        stream,
        session_token,
        app_version,
        Instant::now() + Duration::from_secs(10),
        &never_stop,
    )
}

/// Deadline-bounded, shutdown-cancellable server handshake over generic `Read + Write` (EXT-B06).
pub fn server_handshake_bounded<S: Read + Write>(
    stream: &mut S,
    session_token: &[u8; 32],
    app_version: &str,
    deadline: Instant,
    shutdown: &AtomicBool,
) -> Result<(), ProtocolError> {
    let server_nonce = hex_encode_lower(&generate_random_32()?);
    write_wire_frame(
        stream,
        &HandshakeFrame::HelloChallenge {
            protocol_version: IPC_PROTOCOL_VERSION,
            server_nonce: server_nonce.clone(),
        },
    )?;

    let Some(frame) = read_json_frame_bounded::<_, HandshakeFrame>(stream, deadline, shutdown)?
    else {
        return Err(ProtocolError::AuthFailed);
    };
    let (proto_ver, client_nonce, client_mac) = match frame {
        HandshakeFrame::HelloAuth {
            protocol_version,
            client_nonce,
            client_mac,
        } => (protocol_version, client_nonce, client_mac),
        _ => {
            let _ = write_wire_frame(
                stream,
                &HandshakeFrame::HelloReject {
                    code: "ipc_auth_failed".to_string(),
                    message: "expected hello_auth frame".to_string(),
                },
            );
            return Err(ProtocolError::AuthFailed);
        }
    };

    if proto_ver != IPC_PROTOCOL_VERSION {
        let _ = write_wire_frame(
            stream,
            &HandshakeFrame::HelloReject {
                code: "unsupported_protocol_version".to_string(),
                message: "unsupported IPC protocol version".to_string(),
            },
        );
        return Err(ProtocolError::UnsupportedVersion);
    }

    if client_nonce.len() != 64 || !client_nonce.bytes().all(|b| b.is_ascii_hexdigit()) {
        let _ = write_wire_frame(
            stream,
            &HandshakeFrame::HelloReject {
                code: "ipc_auth_failed".to_string(),
                message: "invalid client nonce".to_string(),
            },
        );
        return Err(ProtocolError::AuthFailed);
    }

    let expected_c2s = compute_handshake_mac(
        session_token,
        HANDSHAKE_DOMAIN_C2S,
        proto_ver,
        &server_nonce,
        &client_nonce,
    );
    if !ct_eq(client_mac.as_bytes(), expected_c2s.as_bytes()) {
        let _ = write_wire_frame(
            stream,
            &HandshakeFrame::HelloReject {
                code: "ipc_auth_failed".to_string(),
                message: "invalid client authentication tag".to_string(),
            },
        );
        return Err(ProtocolError::AuthFailed);
    }

    let server_mac = compute_handshake_mac(
        session_token,
        HANDSHAKE_DOMAIN_S2C,
        proto_ver,
        &server_nonce,
        &client_nonce,
    );
    write_wire_frame(
        stream,
        &HandshakeFrame::HelloAck {
            protocol_version: IPC_PROTOCOL_VERSION,
            app_version: app_version.to_string(),
            server_mac,
        },
    )?;
    Ok(())
}

/// Full cancellable, deadline-bounded server handshake over `BoundedIpcStream` (both reads AND writes, R2-04).
pub fn server_handshake_stream<S: BoundedIpcStream>(
    stream: &mut S,
    session_token: &[u8; 32],
    app_version: &str,
    deadline: Instant,
    shutdown: &AtomicBool,
) -> Result<(), ProtocolError> {
    let server_nonce = hex_encode_lower(&generate_random_32()?);
    write_wire_frame_stream(
        stream,
        &HandshakeFrame::HelloChallenge {
            protocol_version: IPC_PROTOCOL_VERSION,
            server_nonce: server_nonce.clone(),
        },
        deadline,
        shutdown,
    )?;

    let Some(frame) = read_json_frame_stream::<_, HandshakeFrame>(stream, deadline, shutdown)?
    else {
        return Err(ProtocolError::AuthFailed);
    };
    let (proto_ver, client_nonce, client_mac) = match frame {
        HandshakeFrame::HelloAuth {
            protocol_version,
            client_nonce,
            client_mac,
        } => (protocol_version, client_nonce, client_mac),
        _ => {
            let _ = write_wire_frame_stream(
                stream,
                &HandshakeFrame::HelloReject {
                    code: "ipc_auth_failed".to_string(),
                    message: "expected hello_auth frame".to_string(),
                },
                deadline,
                shutdown,
            );
            return Err(ProtocolError::AuthFailed);
        }
    };

    if proto_ver != IPC_PROTOCOL_VERSION {
        let _ = write_wire_frame_stream(
            stream,
            &HandshakeFrame::HelloReject {
                code: "unsupported_protocol_version".to_string(),
                message: "unsupported IPC protocol version".to_string(),
            },
            deadline,
            shutdown,
        );
        return Err(ProtocolError::UnsupportedVersion);
    }

    if client_nonce.len() != 64 || !client_nonce.bytes().all(|b| b.is_ascii_hexdigit()) {
        let _ = write_wire_frame_stream(
            stream,
            &HandshakeFrame::HelloReject {
                code: "ipc_auth_failed".to_string(),
                message: "invalid client nonce".to_string(),
            },
            deadline,
            shutdown,
        );
        return Err(ProtocolError::AuthFailed);
    }

    let expected_c2s = compute_handshake_mac(
        session_token,
        HANDSHAKE_DOMAIN_C2S,
        proto_ver,
        &server_nonce,
        &client_nonce,
    );
    if !ct_eq(client_mac.as_bytes(), expected_c2s.as_bytes()) {
        let _ = write_wire_frame_stream(
            stream,
            &HandshakeFrame::HelloReject {
                code: "ipc_auth_failed".to_string(),
                message: "invalid client authentication tag".to_string(),
            },
            deadline,
            shutdown,
        );
        return Err(ProtocolError::AuthFailed);
    }

    let server_mac = compute_handshake_mac(
        session_token,
        HANDSHAKE_DOMAIN_S2C,
        proto_ver,
        &server_nonce,
        &client_nonce,
    );
    write_wire_frame_stream(
        stream,
        &HandshakeFrame::HelloAck {
            protocol_version: IPC_PROTOCOL_VERSION,
            app_version: app_version.to_string(),
            server_mac,
        },
        deadline,
        shutdown,
    )?;
    Ok(())
}

/// Executes the client side of the mutual HMAC-SHA256 challenge-response handshake on a stream.
pub fn client_handshake<S: Read + Write>(
    stream: &mut S,
    session_token: &[u8; 32],
) -> Result<String, ProtocolError> {
    let Some(challenge) = read_json_frame::<_, HandshakeFrame>(stream)? else {
        return Err(ProtocolError::AuthFailed);
    };
    let (proto_ver, server_nonce) = match challenge {
        HandshakeFrame::HelloChallenge {
            protocol_version,
            server_nonce,
        } => (protocol_version, server_nonce),
        _ => return Err(ProtocolError::AuthFailed),
    };

    if proto_ver != IPC_PROTOCOL_VERSION {
        return Err(ProtocolError::UnsupportedVersion);
    }
    if server_nonce.len() != 64 || !server_nonce.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(ProtocolError::AuthFailed);
    }

    let client_nonce = hex_encode_lower(&generate_random_32()?);
    let client_mac = compute_handshake_mac(
        session_token,
        HANDSHAKE_DOMAIN_C2S,
        proto_ver,
        &server_nonce,
        &client_nonce,
    );
    write_wire_frame(
        stream,
        &HandshakeFrame::HelloAuth {
            protocol_version: IPC_PROTOCOL_VERSION,
            client_nonce: client_nonce.clone(),
            client_mac,
        },
    )?;

    let Some(ack) = read_json_frame::<_, HandshakeFrame>(stream)? else {
        return Err(ProtocolError::AuthFailed);
    };
    match ack {
        HandshakeFrame::HelloAck {
            protocol_version,
            app_version,
            server_mac,
        } => {
            if protocol_version != IPC_PROTOCOL_VERSION {
                return Err(ProtocolError::UnsupportedVersion);
            }
            let expected_s2c = compute_handshake_mac(
                session_token,
                HANDSHAKE_DOMAIN_S2C,
                protocol_version,
                &server_nonce,
                &client_nonce,
            );
            if !ct_eq(server_mac.as_bytes(), expected_s2c.as_bytes()) {
                return Err(ProtocolError::AuthFailed);
            }
            Ok(app_version)
        }
        HandshakeFrame::HelloReject { .. } => Err(ProtocolError::AuthFailed),
        _ => Err(ProtocolError::AuthFailed),
    }
}

/// Platform-local authenticated client stream to ChatQuarry Desktop (`UnixStream` on Unix,
/// Named Pipe handle on Windows).
#[cfg(unix)]
pub fn connect_desktop_ipc(
    runtime_dir: &Path,
) -> Result<std::os::unix::net::UnixStream, ProtocolError> {
    reject_if_symlink(runtime_dir)?;
    let sock_path = runtime_dir.join(IPC_SOCKET_FILENAME);
    reject_if_symlink(&sock_path)?;
    std::os::unix::net::UnixStream::connect(&sock_path).map_err(|e| match e.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused => {
            ProtocolError::DesktopNotRunning
        }
        _ => ProtocolError::from_io(&e, "connect_desktop_unix_socket"),
    })
}

#[cfg(windows)]
unsafe fn wait_overlapped_or_cancel(
    handle: windows_sys::Win32::Foundation::HANDLE,
    ov: &mut windows_sys::Win32::System::IO::OVERLAPPED,
    event: windows_sys::Win32::Foundation::HANDLE,
    deadline: Option<Instant>,
    shutdown: &AtomicBool,
    io_context: &'static str,
) -> Result<u32, ProtocolError> {
    use windows_sys::Win32::Foundation::{
        GetLastError, ERROR_BROKEN_PIPE, ERROR_OPERATION_ABORTED, ERROR_PIPE_NOT_CONNECTED,
        WAIT_OBJECT_0, WAIT_TIMEOUT,
    };
    use windows_sys::Win32::System::Threading::WaitForSingleObject;
    use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult};

    loop {
        let expired = deadline.is_some_and(|d| Instant::now() >= d);
        if shutdown.load(Ordering::SeqCst) || expired {
            // R2-04: Cancel pending IRP and ALWAYS wait for kernel completion via
            // `GetOverlappedResult(..., bWait = 1)` BEFORE releasing stack `OVERLAPPED` / buffer!
            CancelIoEx(handle, ov);
            let mut cancelled_bytes = 0u32;
            let _ = GetOverlappedResult(handle, ov, &mut cancelled_bytes, 1);
            return Err(ProtocolError::Timeout);
        }

        let wait_ms = match deadline {
            Some(d) => {
                let rem = d.saturating_duration_since(Instant::now());
                (rem.as_millis().min(200) as u32).max(1)
            }
            None => 200,
        };

        let wait = WaitForSingleObject(event, wait_ms);
        if wait == WAIT_OBJECT_0 {
            let mut transferred = 0u32;
            let ok = GetOverlappedResult(handle, ov, &mut transferred, 0);
            if ok != 0 {
                return Ok(transferred);
            }
            let err_code = GetLastError();
            if err_code == ERROR_BROKEN_PIPE || err_code == ERROR_PIPE_NOT_CONNECTED {
                return Ok(0);
            }
            if err_code == ERROR_OPERATION_ABORTED {
                return Err(ProtocolError::Timeout);
            }
            return Err(ProtocolError::from_io(
                &io::Error::last_os_error(),
                io_context,
            ));
        } else if wait == WAIT_TIMEOUT {
            continue;
        } else {
            let err = io::Error::last_os_error();
            CancelIoEx(handle, ov);
            let mut cancelled_bytes = 0u32;
            let _ = GetOverlappedResult(handle, ov, &mut cancelled_bytes, 1);
            return Err(ProtocolError::from_io(&err, io_context));
        }
    }
}

/// Owned Windows overlapped Named Pipe handle supporting full cancellable, deadline-bounded
/// reads and writes without ever handing an overlapped handle to plain blocking `std::fs::File` (R2-04).
#[cfg(windows)]
pub struct WindowsOverlappedPipe {
    handle: windows_sys::Win32::Foundation::HANDLE,
    event: windows_sys::Win32::Foundation::HANDLE,
}

#[cfg(windows)]
unsafe impl Send for WindowsOverlappedPipe {}

#[cfg(windows)]
impl WindowsOverlappedPipe {
    unsafe fn from_raw_handle_checked(
        handle: windows_sys::Win32::Foundation::HANDLE,
    ) -> Result<Self, ProtocolError> {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::CreateEventW;

        let event = CreateEventW(std::ptr::null(), 1, 0, std::ptr::null());
        if event.is_null() {
            let err = io::Error::last_os_error();
            CloseHandle(handle);
            return Err(ProtocolError::from_io(&err, "create_pipe_io_event"));
        }
        Ok(Self { handle, event })
    }

    fn read_once_bounded(
        &mut self,
        buf: &mut [u8],
        deadline: Instant,
        shutdown: &AtomicBool,
    ) -> Result<usize, ProtocolError> {
        use windows_sys::Win32::Foundation::{
            GetLastError, ERROR_BROKEN_PIPE, ERROR_IO_PENDING, ERROR_PIPE_NOT_CONNECTED,
        };
        use windows_sys::Win32::Storage::FileSystem::ReadFile;
        use windows_sys::Win32::System::Threading::ResetEvent;
        use windows_sys::Win32::System::IO::OVERLAPPED;

        if buf.is_empty() {
            return Ok(0);
        }
        if shutdown.load(Ordering::SeqCst) || Instant::now() >= deadline {
            return Err(ProtocolError::Timeout);
        }

        let to_read = buf.len().min(u32::MAX as usize) as u32;
        unsafe {
            ResetEvent(self.event);
            let mut ov: OVERLAPPED = std::mem::zeroed();
            ov.hEvent = self.event;
            let mut read_now = 0u32;
            let ok = ReadFile(
                self.handle,
                buf.as_mut_ptr(),
                to_read,
                &mut read_now,
                &mut ov,
            );
            if ok != 0 {
                return Ok(read_now as usize);
            }
            let err_code = GetLastError();
            if err_code == ERROR_IO_PENDING {
                let n = wait_overlapped_or_cancel(
                    self.handle,
                    &mut ov,
                    self.event,
                    Some(deadline),
                    shutdown,
                    "overlapped_read_pipe",
                )?;
                return Ok(n as usize);
            }
            if err_code == ERROR_BROKEN_PIPE || err_code == ERROR_PIPE_NOT_CONNECTED {
                return Ok(0);
            }
            Err(ProtocolError::from_io(
                &io::Error::last_os_error(),
                "read_windows_overlapped_pipe",
            ))
        }
    }

    fn write_once_bounded(
        &mut self,
        buf: &[u8],
        deadline: Instant,
        shutdown: &AtomicBool,
    ) -> Result<usize, ProtocolError> {
        use windows_sys::Win32::Foundation::{
            GetLastError, ERROR_BROKEN_PIPE, ERROR_IO_PENDING, ERROR_PIPE_NOT_CONNECTED,
        };
        use windows_sys::Win32::Storage::FileSystem::WriteFile;
        use windows_sys::Win32::System::Threading::ResetEvent;
        use windows_sys::Win32::System::IO::OVERLAPPED;

        if buf.is_empty() {
            return Ok(0);
        }
        if shutdown.load(Ordering::SeqCst) || Instant::now() >= deadline {
            return Err(ProtocolError::Timeout);
        }

        let to_write = buf.len().min(u32::MAX as usize) as u32;
        unsafe {
            ResetEvent(self.event);
            let mut ov: OVERLAPPED = std::mem::zeroed();
            ov.hEvent = self.event;
            let mut written_now = 0u32;
            let ok = WriteFile(
                self.handle,
                buf.as_ptr(),
                to_write,
                &mut written_now,
                &mut ov,
            );
            if ok != 0 {
                return Ok(written_now as usize);
            }
            let err_code = GetLastError();
            if err_code == ERROR_IO_PENDING {
                let n = wait_overlapped_or_cancel(
                    self.handle,
                    &mut ov,
                    self.event,
                    Some(deadline),
                    shutdown,
                    "overlapped_write_pipe",
                )?;
                return Ok(n as usize);
            }
            if err_code == ERROR_BROKEN_PIPE || err_code == ERROR_PIPE_NOT_CONNECTED {
                return Err(ProtocolError::UnexpectedEof);
            }
            Err(ProtocolError::from_io(
                &io::Error::last_os_error(),
                "write_windows_overlapped_pipe",
            ))
        }
    }
}

#[cfg(windows)]
impl BoundedIpcStream for WindowsOverlappedPipe {
    fn read_exact_bounded_ipc(
        &mut self,
        buf: &mut [u8],
        allow_eof_at_zero: bool,
        deadline: Instant,
        shutdown: &AtomicBool,
    ) -> Result<bool, ProtocolError> {
        let mut read_so_far = 0usize;
        while read_so_far < buf.len() {
            let n = self.read_once_bounded(&mut buf[read_so_far..], deadline, shutdown)?;
            if n == 0 {
                if allow_eof_at_zero && read_so_far == 0 {
                    return Ok(false);
                }
                return Err(ProtocolError::UnexpectedEof);
            }
            read_so_far += n;
        }
        Ok(true)
    }

    fn write_all_bounded_ipc(
        &mut self,
        buf: &[u8],
        deadline: Instant,
        shutdown: &AtomicBool,
    ) -> Result<(), ProtocolError> {
        let mut written = 0usize;
        while written < buf.len() {
            let n = self.write_once_bounded(&buf[written..], deadline, shutdown)?;
            if n == 0 {
                return Err(ProtocolError::UnexpectedEof);
            }
            written += n;
        }
        Ok(())
    }
}

#[cfg(windows)]
impl Read for WindowsOverlappedPipe {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let never = AtomicBool::new(false);
        self.read_once_bounded(buf, Instant::now() + Duration::from_secs(15), &never)
            .map_err(|e| match e {
                ProtocolError::Timeout => io::Error::new(io::ErrorKind::TimedOut, e.to_string()),
                _ => io::Error::other(e.to_string()),
            })
    }
}

#[cfg(windows)]
impl Write for WindowsOverlappedPipe {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let never = AtomicBool::new(false);
        self.write_once_bounded(buf, Instant::now() + Duration::from_secs(15), &never)
            .map_err(|e| match e {
                ProtocolError::Timeout => io::Error::new(io::ErrorKind::TimedOut, e.to_string()),
                _ => io::Error::other(e.to_string()),
            })
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(windows)]
impl Drop for WindowsOverlappedPipe {
    fn drop(&mut self) {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::IO::CancelIoEx;
        unsafe {
            CancelIoEx(self.handle, std::ptr::null());
            CloseHandle(self.event);
            CloseHandle(self.handle);
        }
    }
}

#[cfg(windows)]
pub fn connect_desktop_ipc(runtime_dir: &Path) -> Result<WindowsOverlappedPipe, ProtocolError> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{
        GetLastError, ERROR_FILE_NOT_FOUND, ERROR_PIPE_BUSY, GENERIC_READ, GENERIC_WRITE,
        INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_OVERLAPPED, OPEN_EXISTING,
    };
    use windows_sys::Win32::System::Pipes::WaitNamedPipeW;

    reject_if_symlink(runtime_dir)?;
    let ep_path = runtime_dir.join(IPC_ENDPOINT_FILENAME);
    reject_if_symlink(&ep_path)?;
    let pipe_name = fs::read_to_string(&ep_path).map_err(|e| {
        if e.kind() == io::ErrorKind::NotFound {
            ProtocolError::DesktopNotRunning
        } else {
            ProtocolError::from_io(&e, "read_windows_pipe_endpoint")
        }
    })?;
    let trimmed = pipe_name.trim();
    if !trimmed.starts_with(r"\\.\pipe\chatquarry-ipc-") {
        return Err(ProtocolError::InvalidInput("invalid windows pipe endpoint"));
    }

    let wide_name: Vec<u16> = std::ffi::OsStr::new(trimmed)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    // Retry briefly when all pipe instances are momentarily busy (EXT-B11, R2-04).
    for attempt in 0..4 {
        let handle = unsafe {
            CreateFileW(
                wide_name.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                std::ptr::null_mut(),
            )
        };
        if handle != INVALID_HANDLE_VALUE {
            return unsafe { WindowsOverlappedPipe::from_raw_handle_checked(handle) };
        }
        let err_code = unsafe { GetLastError() };
        if err_code == ERROR_PIPE_BUSY && attempt < 3 {
            let waited = unsafe { WaitNamedPipeW(wide_name.as_ptr(), 3_000) };
            if waited == 0 {
                return Err(ProtocolError::Timeout);
            }
            continue;
        }
        if err_code == ERROR_FILE_NOT_FOUND {
            return Err(ProtocolError::DesktopNotRunning);
        }
        return Err(ProtocolError::from_io(
            &io::Error::last_os_error(),
            "open_windows_named_pipe",
        ));
    }
    Err(ProtocolError::Timeout)
}

/// Acquires an exclusive non-blocking lock on `runtime_dir/ipc.lock` so a second instance
/// can never unlink an active listener's socket or clobber its session token (EXT-B08).
fn acquire_runtime_lock(runtime_dir: &Path) -> Result<File, ProtocolError> {
    let lock_path = runtime_dir.join(IPC_LOCK_FILENAME);
    reject_if_symlink(&lock_path)?;
    let mut opts = OpenOptions::new();
    opts.read(true).write(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let lock_file = opts
        .open(&lock_path)
        .map_err(|e| ProtocolError::from_io(&e, "open_ipc_lock"))?;
    #[cfg(windows)]
    apply_windows_owner_only_dacl(&lock_path)?;

    lock_file.try_lock_exclusive().map_err(|e| {
        if e.kind() == io::ErrorKind::WouldBlock {
            ProtocolError::AlreadyInUse
        } else {
            ProtocolError::from_io(&e, "lock_ipc_runtime")
        }
    })?;
    Ok(lock_file)
}

/// Platform-local authenticated server listener (`UnixListener` on Unix with `0600` perms;
/// owner-only Named Pipe on Windows). Holds exclusive `ipc.lock` and verifies object identity
/// `(dev, ino)` before cleanup on Drop (EXT-B08).
#[cfg(unix)]
pub struct LocalIpcListener {
    listener: std::os::unix::net::UnixListener,
    runtime_dir: PathBuf,
    sock_path: PathBuf,
    sock_dev_ino: (u64, u64),
    token_path: PathBuf,
    token_dev_ino: (u64, u64),
    session_token: [u8; 32],
    _lock_file: File,
}

#[cfg(unix)]
impl LocalIpcListener {
    pub fn bind(runtime_dir: PathBuf) -> Result<Self, ProtocolError> {
        use std::os::unix::fs::{FileTypeExt, MetadataExt};

        reject_if_symlink(&runtime_dir)?;
        fs::create_dir_all(&runtime_dir)
            .map_err(|e| ProtocolError::from_io(&e, "create_ipc_runtime_dir"))?;
        reject_if_symlink(&runtime_dir)?;
        set_private_dir_perms(&runtime_dir)?;
        verify_runtime_dir_secure(&runtime_dir)?;

        // 1. Acquire exclusive runtime lock BEFORE touching any socket or token file!
        let lock_file = acquire_runtime_lock(&runtime_dir)?;

        // 2. Verify any pre-existing path is a truly stale Unix socket (refuse non-sockets & live listeners!).
        let sock_path = runtime_dir.join(IPC_SOCKET_FILENAME);
        reject_if_symlink(&sock_path)?;
        if let Ok(meta) = fs::symlink_metadata(&sock_path) {
            if !meta.file_type().is_socket() {
                return Err(ProtocolError::PermissionViolation(
                    "existing ipc.sock path is not a Unix domain socket",
                ));
            }
            match std::os::unix::net::UnixStream::connect(&sock_path) {
                Ok(_) => return Err(ProtocolError::AlreadyInUse),
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::ConnectionRefused | io::ErrorKind::NotFound
                    ) =>
                {
                    fs::remove_file(&sock_path)
                        .map_err(|re| ProtocolError::from_io(&re, "remove_stale_ipc_sock"))?;
                }
                Err(e) => {
                    return Err(ProtocolError::from_io(&e, "probe_existing_ipc_sock"));
                }
            }
        }

        let session_token = generate_random_32()?;
        let token_path = write_session_token(&runtime_dir, &session_token)?;
        let token_meta = fs::symlink_metadata(&token_path)
            .map_err(|e| ProtocolError::from_io(&e, "stat_written_token"))?;
        let token_dev_ino = (token_meta.dev(), token_meta.ino());

        let listener = std::os::unix::net::UnixListener::bind(&sock_path)
            .map_err(|e| ProtocolError::from_io(&e, "bind_ipc_unix_socket"))?;
        set_private_file_perms(&sock_path)?;
        let sock_meta = fs::symlink_metadata(&sock_path)
            .map_err(|e| ProtocolError::from_io(&e, "stat_bound_sock"))?;
        let sock_dev_ino = (sock_meta.dev(), sock_meta.ino());

        listener
            .set_nonblocking(true)
            .map_err(|e| ProtocolError::from_io(&e, "set_ipc_nonblocking"))?;

        Ok(Self {
            listener,
            runtime_dir,
            sock_path,
            sock_dev_ino,
            token_path,
            token_dev_ino,
            session_token,
            _lock_file: lock_file,
        })
    }

    pub fn runtime_dir(&self) -> &Path {
        &self.runtime_dir
    }

    pub fn session_token(&self) -> &[u8; 32] {
        &self.session_token
    }

    /// Non-blocking accept returning `Ok(None)` on `WouldBlock`.
    /// Sets short 200ms read & write timeouts so worker threads obey absolute deadlines and fast shutdown.
    pub fn try_accept(&self) -> Result<Option<std::os::unix::net::UnixStream>, ProtocolError> {
        match self.listener.accept() {
            Ok((stream, _addr)) => {
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
                let _ = stream.set_write_timeout(Some(Duration::from_millis(200)));
                Ok(Some(stream))
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(None),
            Err(e) => Err(ProtocolError::from_io(&e, "accept_ipc_unix_socket")),
        }
    }
}

#[cfg(unix)]
impl Drop for LocalIpcListener {
    fn drop(&mut self) {
        use std::os::unix::fs::MetadataExt;
        // Only remove files whose (dev, ino) still match the exact objects this listener created!
        if let Ok(meta) = fs::symlink_metadata(&self.sock_path) {
            if (meta.dev(), meta.ino()) == self.sock_dev_ino {
                let _ = fs::remove_file(&self.sock_path);
            }
        }
        if let Ok(meta) = fs::symlink_metadata(&self.token_path) {
            if (meta.dev(), meta.ino()) == self.token_dev_ino {
                let _ = fs::remove_file(&self.token_path);
            }
        }
        for b in &mut self.session_token {
            unsafe { std::ptr::write_volatile(b, 0) };
        }
        let _ = self._lock_file.unlock();
    }
}

#[cfg(windows)]
pub struct LocalIpcListener {
    runtime_dir: PathBuf,
    endpoint_path: PathBuf,
    token_path: PathBuf,
    pipe_name: String,
    session_token: [u8; 32],
    _lock_file: File,
}

#[cfg(windows)]
impl LocalIpcListener {
    pub fn bind(runtime_dir: PathBuf) -> Result<Self, ProtocolError> {
        reject_if_symlink(&runtime_dir)?;
        fs::create_dir_all(&runtime_dir)
            .map_err(|e| ProtocolError::from_io(&e, "create_ipc_runtime_dir"))?;
        reject_if_symlink(&runtime_dir)?;
        set_private_dir_perms(&runtime_dir)?;

        let lock_file = acquire_runtime_lock(&runtime_dir)?;

        let session_token = generate_random_32()?;
        let token_path = write_session_token(&runtime_dir, &session_token)?;

        let pipe_name = format!(r"\\.\pipe\chatquarry-ipc-{}", Uuid::new_v4());
        let endpoint_path = runtime_dir.join(IPC_ENDPOINT_FILENAME);
        reject_if_symlink(&endpoint_path)?;
        fs::write(&endpoint_path, pipe_name.as_bytes())
            .map_err(|e| ProtocolError::from_io(&e, "write_windows_pipe_endpoint"))?;
        set_private_file_perms(&endpoint_path)?;

        Ok(Self {
            runtime_dir,
            endpoint_path,
            token_path,
            pipe_name,
            session_token,
            _lock_file: lock_file,
        })
    }

    pub fn runtime_dir(&self) -> &Path {
        &self.runtime_dir
    }

    pub fn session_token(&self) -> &[u8; 32] {
        &self.session_token
    }

    /// Overlapped Named Pipe accept that polls `shutdown` every 200ms, cancels via `CancelIoEx`,
    /// ALWAYS waits for `GetOverlappedResult(..., bWait = 1)` before freeing stack `OVERLAPPED`,
    /// and returns a cancellable `WindowsOverlappedPipe` (EXT-B06, EXT-B11, R2-04).
    pub fn accept_with_shutdown(
        &self,
        shutdown: &AtomicBool,
    ) -> Result<Option<WindowsOverlappedPipe>, ProtocolError> {
        use std::ffi::OsStr;
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Foundation::{
            CloseHandle, GetLastError, LocalFree, ERROR_IO_PENDING, ERROR_PIPE_CONNECTED,
            INVALID_HANDLE_VALUE,
        };
        use windows_sys::Win32::Security::Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW;
        use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
        use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX};
        use windows_sys::Win32::System::Pipes::{
            ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
            PIPE_TYPE_BYTE, PIPE_WAIT,
        };
        use windows_sys::Win32::System::Threading::CreateEventW;
        use windows_sys::Win32::System::IO::OVERLAPPED;

        if shutdown.load(Ordering::SeqCst) {
            return Ok(None);
        }

        let wide_name: Vec<u16> = OsStr::new(&self.pipe_name)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let wide_sddl: Vec<u16> = OsStr::new("D:P(A;;GA;;;OW)")
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();

        let mut sd_ptr: *mut core::ffi::c_void = std::ptr::null_mut();
        let ok_sd = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                wide_sddl.as_ptr(),
                1,
                &mut sd_ptr,
                std::ptr::null_mut(),
            )
        };
        if ok_sd == 0 || sd_ptr.is_null() {
            return Err(ProtocolError::PermissionViolation(
                "build_windows_pipe_dacl",
            ));
        }

        let sa = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd_ptr,
            bInheritHandle: 0,
        };

        let handle = unsafe {
            let h = CreateNamedPipeW(
                wide_name.as_ptr(),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                4,
                MAX_FRAME_BYTES as u32,
                MAX_FRAME_BYTES as u32,
                15_000,
                &sa,
            );
            LocalFree(sd_ptr);
            h
        };

        if handle == INVALID_HANDLE_VALUE {
            return Err(ProtocolError::from_io(
                &io::Error::last_os_error(),
                "create_windows_named_pipe",
            ));
        }

        let event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        if event.is_null() {
            unsafe { CloseHandle(handle) };
            return Err(ProtocolError::from_io(
                &io::Error::last_os_error(),
                "create_overlapped_event",
            ));
        }

        let mut ov: OVERLAPPED = unsafe { std::mem::zeroed() };
        ov.hEvent = event;

        let connected = unsafe { ConnectNamedPipe(handle, &mut ov) };
        if connected == 0 {
            let err_code = unsafe { GetLastError() };
            if err_code == ERROR_IO_PENDING {
                match unsafe {
                    wait_overlapped_or_cancel(
                        handle,
                        &mut ov,
                        event,
                        None,
                        shutdown,
                        "overlapped_connect_pipe",
                    )
                } {
                    Ok(_) => {}
                    Err(ProtocolError::Timeout) => {
                        unsafe {
                            CloseHandle(event);
                            CloseHandle(handle);
                        }
                        return Ok(None);
                    }
                    Err(e) => {
                        unsafe {
                            CloseHandle(event);
                            CloseHandle(handle);
                        }
                        return Err(e);
                    }
                }
            } else if err_code != ERROR_PIPE_CONNECTED {
                let err = io::Error::last_os_error();
                unsafe {
                    CloseHandle(event);
                    CloseHandle(handle);
                }
                return Err(ProtocolError::from_io(&err, "connect_windows_named_pipe"));
            }
        }

        unsafe { CloseHandle(event) };
        let pipe = unsafe { WindowsOverlappedPipe::from_raw_handle_checked(handle)? };
        Ok(Some(pipe))
    }
}

#[cfg(windows)]
impl Drop for LocalIpcListener {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.endpoint_path);
        let _ = fs::remove_file(&self.token_path);
        for b in &mut self.session_token {
            unsafe { std::ptr::write_volatile(b, 0) };
        }
        let _ = self._lock_file.unlock();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn wire_frame_roundtrip_and_256kib_limit() {
        let req = IpcRequest::Ping;
        let mut buf = Vec::new();
        write_wire_frame(&mut buf, &req).unwrap();
        let mut cursor = Cursor::new(buf);
        let decoded: IpcRequest = read_json_frame(&mut cursor).unwrap().unwrap();
        assert_eq!(decoded, IpcRequest::Ping);
        assert!(read_wire_frame(&mut cursor).unwrap().is_none());

        // Oversized header (> 256 KiB) MUST fail before allocating.
        let mut bad = ((MAX_FRAME_BYTES as u32) + 1).to_le_bytes().to_vec();
        bad.extend_from_slice(b"{}");
        let err = read_wire_frame(&mut Cursor::new(bad)).unwrap_err();
        assert!(matches!(err, ProtocolError::FrameTooLarge));
    }

    #[test]
    fn base64_strict_roundtrip_and_rejects_bad_input() {
        for sample in [
            b"".as_slice(),
            b"a",
            b"ab",
            b"abc",
            b"hello chatquarry \x00\xff",
        ] {
            let enc = encode_base64(sample);
            let dec = decode_base64_strict(&enc).unwrap();
            assert_eq!(dec, sample);
        }
        assert!(decode_base64_strict("abc").is_err());
        assert!(decode_base64_strict("a=aa").is_err());
        assert!(decode_base64_strict("!!!!").is_err());
    }

    #[test]
    fn chromium_extension_id_validation() {
        assert!(is_valid_chromium_extension_id(
            "abcdefghijklmnopabcdefghijklmnop"
        ));
        assert!(!is_valid_chromium_extension_id("short"));
        assert!(!is_valid_chromium_extension_id(
            "ABCDEFGHIJKLMNOPABCDEFGHIJKLMNOP"
        ));
        assert!(!is_valid_chromium_extension_id(
            "qbcdefghijklmnopabcdefghijklmnop"
        ));
    }

    #[cfg(unix)]
    #[test]
    fn mutual_hmac_handshake_passes_valid_and_rejects_bad_token() {
        use std::os::unix::net::UnixStream;
        use std::thread;

        let token = generate_random_32().unwrap();
        let wrong_token = generate_random_32().unwrap();

        // 1. Valid mutual handshake succeeds.
        let (mut s, mut c) = UnixStream::pair().unwrap();
        let t = thread::spawn(move || server_handshake(&mut s, &token, "0.1.0-alpha.0"));
        let app_ver = client_handshake(&mut c, &token).unwrap();
        assert_eq!(app_ver, "0.1.0-alpha.0");
        t.join().unwrap().unwrap();

        // 2. Wrong client token is rejected by server.
        let (mut s2, mut c2) = UnixStream::pair().unwrap();
        let t2 = thread::spawn(move || server_handshake(&mut s2, &token, "0.1.0-alpha.0"));
        assert!(matches!(
            client_handshake(&mut c2, &wrong_token),
            Err(ProtocolError::AuthFailed)
        ));
        assert!(matches!(t2.join().unwrap(), Err(ProtocolError::AuthFailed)));
    }

    #[test]
    fn runtime_dir_for_vault_isolates_sibling_custom_vaults() {
        let base = Path::new("/tmp/cq-multi-test");
        let std_dir = runtime_dir_for_vault(&base.join("vault")).unwrap();
        assert_eq!(std_dir, base.join(".cq-runtime"));

        let dir_a = runtime_dir_for_vault(&base.join("vault_a")).unwrap();
        let dir_b = runtime_dir_for_vault(&base.join("vault_b")).unwrap();
        assert_ne!(dir_a, dir_b);
        assert_ne!(dir_a, std_dir);
    }

    #[cfg(unix)]
    #[test]
    fn ext_b06_b08_n06_bounded_deadline_token_perms_and_exclusive_listener_lock() {
        use std::os::unix::fs::PermissionsExt;
        use std::os::unix::net::UnixStream;
        use tempfile::TempDir;

        // 1. Bounded frame reader honors short deadline and shutdown cancellation (EXT-B06)
        let (mut srv, _cli_hold) = UnixStream::pair().unwrap();
        srv.set_read_timeout(Some(Duration::from_millis(50)))
            .unwrap();
        let stop = AtomicBool::new(false);
        let started = Instant::now();
        let err = read_wire_frame_bounded(&mut srv, started + Duration::from_millis(180), &stop)
            .unwrap_err();
        assert!(matches!(err, ProtocolError::Timeout));
        assert!(started.elapsed() < Duration::from_secs(2));

        // 2. read_session_token rejects loose permissions and oversized files (EXT-N06)
        let tmp = TempDir::new().unwrap();
        let rdir = tmp.path().join(".cq-runtime");
        let tok = generate_random_32().unwrap();
        let tok_path = write_session_token(&rdir, &tok).unwrap();
        assert_eq!(read_session_token(&rdir).unwrap(), tok);

        fs::set_permissions(&tok_path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(matches!(
            read_session_token(&rdir),
            Err(ProtocolError::PermissionViolation(_))
        ));
        fs::set_permissions(&tok_path, fs::Permissions::from_mode(0o600)).unwrap();
        fs::write(&tok_path, vec![b'a'; 200]).unwrap();
        assert!(matches!(
            read_session_token(&rdir),
            Err(ProtocolError::AuthFailed)
        ));

        // 3. Exclusive runtime lock blocks a second LocalIpcListener without harming the live one (EXT-B08)
        let rdir2 = tmp.path().join(".cq-runtime-lock");
        let listener1 = LocalIpcListener::bind(rdir2.clone()).unwrap();
        let sock_path = rdir2.join(IPC_SOCKET_FILENAME);
        let token_path = rdir2.join(IPC_TOKEN_FILENAME);
        assert!(sock_path.exists());
        assert!(token_path.exists());

        let dup_err = LocalIpcListener::bind(rdir2.clone())
            .err()
            .expect("second bind must fail");
        assert!(matches!(dup_err, ProtocolError::AlreadyInUse));
        // Live listener's socket and token remain completely intact!
        assert!(sock_path.exists());
        assert!(token_path.exists());

        // Drop listener1 -> cleans up its own socket & token.
        drop(listener1);
        assert!(!sock_path.exists());
        assert!(!token_path.exists());

        // Unexpected non-socket regular file at ipc.sock is rejected safely without deleting it!
        fs::write(&sock_path, b"not-a-socket").unwrap();
        assert!(matches!(
            LocalIpcListener::bind(rdir2.clone()),
            Err(ProtocolError::PermissionViolation(_))
        ));
        assert!(sock_path.is_file());
        fs::remove_file(&sock_path).unwrap();

        // Genuine stale dead Unix socket (e.g., left after SIGKILL crash) recovers cleanly!
        {
            let _dead_sock = std::os::unix::net::UnixListener::bind(&sock_path).unwrap();
        }
        assert!(sock_path.exists());
        let listener2 = LocalIpcListener::bind(rdir2.clone()).unwrap();
        assert!(sock_path.exists());
        drop(listener2);
        assert!(!sock_path.exists());
    }

    #[cfg(windows)]
    #[test]
    fn windows_cancel_pending_accept_and_wait_for_completion() {
        use std::sync::Arc;
        use std::thread;
        use tempfile::TempDir;

        let tmp = TempDir::new().unwrap();
        let listener = LocalIpcListener::bind(tmp.path().join(".cq-runtime")).unwrap();
        let shutdown = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&shutdown);

        let handle = thread::spawn(move || listener.accept_with_shutdown(&stop_flag));
        thread::sleep(Duration::from_millis(80));
        let t0 = Instant::now();
        shutdown.store(true, Ordering::SeqCst);
        let res = handle.join().unwrap().unwrap();
        assert!(res.is_none());
        assert!(t0.elapsed() < Duration::from_secs(2));
    }

    #[cfg(windows)]
    #[test]
    fn windows_shutdown_during_partial_frame_read() {
        use std::sync::Arc;
        use std::thread;
        use tempfile::TempDir;

        let tmp = TempDir::new().unwrap();
        let rdir = tmp.path().join(".cq-runtime");
        let listener = LocalIpcListener::bind(rdir.clone()).unwrap();
        let shutdown = Arc::new(AtomicBool::new(false));
        let stop_srv = Arc::clone(&shutdown);

        let srv = thread::spawn(move || {
            let mut pipe = listener.accept_with_shutdown(&stop_srv).unwrap().unwrap();
            let dl = Instant::now() + Duration::from_secs(15);
            read_wire_frame_stream(&mut pipe, dl, &stop_srv)
        });

        thread::sleep(Duration::from_millis(60));
        let mut cli = connect_desktop_ipc(&rdir).unwrap();
        // Send only 2 bytes of the 4-byte length header and stall.
        cli.write_all(&[0x10, 0x00]).unwrap();

        let t0 = Instant::now();
        shutdown.store(true, Ordering::SeqCst);
        let res = srv.join().unwrap();
        assert!(matches!(res, Err(ProtocolError::Timeout)));
        assert!(t0.elapsed() < Duration::from_secs(2));
        drop(cli);
    }

    #[cfg(windows)]
    #[test]
    fn windows_shutdown_during_blocked_response_write() {
        use std::sync::Arc;
        use std::thread;
        use tempfile::TempDir;

        let tmp = TempDir::new().unwrap();
        let rdir = tmp.path().join(".cq-runtime");
        let listener = LocalIpcListener::bind(rdir.clone()).unwrap();
        let shutdown = Arc::new(AtomicBool::new(false));
        let stop_srv = Arc::clone(&shutdown);

        let srv = thread::spawn(move || {
            let mut pipe = listener.accept_with_shutdown(&stop_srv).unwrap().unwrap();
            let big = vec![b'z'; MAX_FRAME_BYTES * 4];
            let dl = Instant::now() + Duration::from_secs(15);
            pipe.write_all_bounded_ipc(&big, dl, &stop_srv)
        });

        thread::sleep(Duration::from_millis(60));
        let _cli_never_reads = connect_desktop_ipc(&rdir).unwrap();
        thread::sleep(Duration::from_millis(80));

        let t0 = Instant::now();
        shutdown.store(true, Ordering::SeqCst);
        let res = srv.join().unwrap();
        assert!(matches!(res, Err(ProtocolError::Timeout)));
        assert!(t0.elapsed() < Duration::from_secs(2));
    }

    #[cfg(windows)]
    #[test]
    fn windows_multiple_native_hosts_connect_concurrently() {
        use std::sync::Arc;
        use std::thread;
        use tempfile::TempDir;

        let tmp = TempDir::new().unwrap();
        let rdir = tmp.path().join(".cq-runtime");
        let listener = Arc::new(LocalIpcListener::bind(rdir.clone()).unwrap());
        let shutdown = Arc::new(AtomicBool::new(false));
        let token = *listener.session_token();

        let srv_listener = Arc::clone(&listener);
        let srv_stop = Arc::clone(&shutdown);
        let srv = thread::spawn(move || {
            let mut workers = Vec::new();
            for _ in 0..3 {
                let mut pipe = srv_listener
                    .accept_with_shutdown(&srv_stop)
                    .unwrap()
                    .unwrap();
                let st = Arc::clone(&srv_stop);
                workers.push(thread::spawn(move || {
                    let dl = Instant::now() + Duration::from_secs(5);
                    server_handshake_stream(&mut pipe, &token, "0.1.0-alpha.0", dl, &st).unwrap();
                }));
            }
            for w in workers {
                w.join().unwrap();
            }
        });

        thread::sleep(Duration::from_millis(60));
        let mut clients = Vec::new();
        for _ in 0..3 {
            let r = rdir.clone();
            clients.push(thread::spawn(move || {
                let mut c = connect_desktop_ipc(&r).unwrap();
                let app = client_handshake(&mut c, &token).unwrap();
                assert_eq!(app, "0.1.0-alpha.0");
            }));
        }
        for c in clients {
            c.join().unwrap();
        }
        srv.join().unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn windows_repeated_start_stop_without_handle_leak() {
        use tempfile::TempDir;

        let tmp = TempDir::new().unwrap();
        let rdir = tmp.path().join(".cq-runtime");
        for _ in 0..5 {
            let listener = LocalIpcListener::bind(rdir.clone()).unwrap();
            let stop = AtomicBool::new(true);
            assert!(listener.accept_with_shutdown(&stop).unwrap().is_none());
            drop(listener);
            assert!(!rdir.join(IPC_ENDPOINT_FILENAME).exists());
            assert!(!rdir.join(IPC_TOKEN_FILENAME).exists());
        }
    }
}
