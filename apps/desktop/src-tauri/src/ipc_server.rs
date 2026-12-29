//! Authenticated local IPC server hosted inside ChatQuarry Desktop's single-writer process.
//!
//! Security & lifecycle boundaries (FRAMEWORK_V2 §7, EXT-B06, EXT-B07, EXT-B08, EXT-B10, EXT-N08):
//! - Shares the exact same `Arc<Mutex<VaultSlot>>` as Tauri commands (zero dual-writer race).
//! - Binds an exclusively-locked owner-only Unix Domain Socket (`0600`) or Windows Named Pipe.
//! - Uses bounded concurrent client workers (`MAX_CONCURRENT_CLIENTS = 4`) so an idle or slow
//!   connection never blocks other tabs, while SQLite writes stay strictly serialized.
//! - Enforces absolute deadlines for handshake (5s), per-frame read (15s), connection lifetime (60s),
//!   and per-connection request cap (128), with fast cancellable shutdown joining all workers.
//! - Keys chunk reassembly by `(scope_id, canonical_outer_event_id)`, enforces `MAX_RAW_CHUNK_BYTES`
//!   (180 KiB) per chunk, validates SHA-256, and strictly binds outer event_id to inner payload event_id.
//! - Exposes ONLY `Ping`, `CreateDefaultScope { platform: "chatgpt", user_confirmed: true }`, and
//!   bounded `SaveWebCaptureChunk`.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use cq_core::domain::IngestLimits;
use cq_protocol::{
    ct_eq, decode_base64_strict, read_json_frame_stream, server_handshake_stream, sha256_hex,
    write_wire_frame_stream, BoundedIpcStream, IpcRequest, IpcResponse, IpcScopeSummary,
    LocalIpcListener, IPC_PROTOCOL_VERSION, MAX_CHUNK_COUNT, MAX_EVENT_BYTES, MAX_RAW_CHUNK_BYTES,
};

use crate::commands::{CommandError, VaultSlot};

const MAX_PENDING_STREAMS: usize = 4;
const MAX_CONCURRENT_CLIENTS: usize = 4;
const STREAM_IDLE_TTL: Duration = Duration::from_secs(30);
const HANDSHAKE_DEADLINE: Duration = Duration::from_secs(5);
const FRAME_READ_DEADLINE: Duration = Duration::from_secs(15);
const CONNECTION_MAX_LIFETIME: Duration = Duration::from_secs(60);
const MAX_REQUESTS_PER_CONNECTION: usize = 128;

type StreamKey = (String, String); // (scope_id, canonical_outer_event_id)

struct PendingCaptureStream {
    scope_id: String,
    canonical_event_id: String,
    chunk_total: u32,
    expected_sha256: String,
    chunks: Vec<Option<Vec<u8>>>,
    received_count: u32,
    total_bytes: usize,
    last_activity: Instant,
}

type SharedPendingMap = Arc<Mutex<HashMap<StreamKey, PendingCaptureStream>>>;

struct ActiveClientGuard(Arc<AtomicUsize>);
impl Drop for ActiveClientGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

pub struct LocalIpcServer {
    shutdown: Arc<AtomicBool>,
    #[cfg_attr(not(any(test, windows)), allow(dead_code))]
    runtime_dir: PathBuf,
    handle: Option<JoinHandle<()>>,
}

impl LocalIpcServer {
    pub fn start(
        runtime_dir: PathBuf,
        vault: Arc<Mutex<VaultSlot>>,
    ) -> Result<Self, cq_protocol::ProtocolError> {
        let listener = LocalIpcListener::bind(runtime_dir.clone())?;
        let shutdown = Arc::new(AtomicBool::new(false));
        let shutdown_flag = Arc::clone(&shutdown);
        let app_version = env!("CARGO_PKG_VERSION").to_string();

        let handle = thread::Builder::new()
            .name("cq-desktop-ipc-accept".to_string())
            .spawn(move || {
                run_accept_loop(listener, vault, shutdown_flag, &app_version);
            })
            .map_err(|e| cq_protocol::ProtocolError::from_io(&e, "spawn_ipc_server_thread"))?;

        Ok(Self {
            shutdown,
            runtime_dir,
            handle: Some(handle),
        })
    }

    #[cfg(test)]
    pub fn runtime_dir(&self) -> &PathBuf {
        &self.runtime_dir
    }

    pub fn stop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for LocalIpcServer {
    fn drop(&mut self) {
        self.stop();
    }
}

fn prune_expired_streams(pending: &SharedPendingMap) {
    if let Ok(mut map) = pending.lock() {
        let now = Instant::now();
        map.retain(|_, s| now.duration_since(s.last_activity) < STREAM_IDLE_TTL);
    }
}

fn reap_finished_workers(workers: &mut Vec<JoinHandle<()>>) {
    let mut i = 0;
    while i < workers.len() {
        if workers[i].is_finished() {
            let h = workers.swap_remove(i);
            let _ = h.join();
        } else {
            i += 1;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_client_worker<S>(
    mut stream: S,
    session_token: [u8; 32],
    app_version: String,
    vault: Arc<Mutex<VaultSlot>>,
    pending: SharedPendingMap,
    shutdown: Arc<AtomicBool>,
    active_clients: Arc<AtomicUsize>,
    workers: &mut Vec<JoinHandle<()>>,
) where
    S: BoundedIpcStream + Send + 'static,
{
    let prev = active_clients.fetch_add(1, Ordering::SeqCst);
    if prev >= MAX_CONCURRENT_CLIENTS {
        active_clients.fetch_sub(1, Ordering::SeqCst);
        let _ = write_wire_frame_stream(
            &mut stream,
            &IpcResponse::Error {
                code: "ipc_busy".to_string(),
                message: "too many concurrent local IPC clients; please retry".to_string(),
            },
            Instant::now() + Duration::from_secs(2),
            &shutdown,
        );
        return;
    }

    let active_for_worker = Arc::clone(&active_clients);
    let spawned = thread::Builder::new()
        .name("cq-desktop-ipc-client".to_string())
        .spawn(move || {
            let _guard = ActiveClientGuard(active_for_worker);
            handle_client_stream(
                &mut stream,
                &session_token,
                &app_version,
                &vault,
                &pending,
                &shutdown,
            );
        });

    match spawned {
        Ok(h) => workers.push(h),
        Err(_) => {
            active_clients.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

#[cfg(unix)]
fn run_accept_loop(
    listener: LocalIpcListener,
    vault: Arc<Mutex<VaultSlot>>,
    shutdown: Arc<AtomicBool>,
    app_version: &str,
) {
    let pending: SharedPendingMap = Arc::new(Mutex::new(HashMap::new()));
    let active_clients = Arc::new(AtomicUsize::new(0));
    let mut workers: Vec<JoinHandle<()>> = Vec::new();
    let token = *listener.session_token();

    while !shutdown.load(Ordering::SeqCst) {
        prune_expired_streams(&pending);
        reap_finished_workers(&mut workers);

        match listener.try_accept() {
            Ok(Some(stream)) => {
                spawn_client_worker(
                    stream,
                    token,
                    app_version.to_string(),
                    Arc::clone(&vault),
                    Arc::clone(&pending),
                    Arc::clone(&shutdown),
                    Arc::clone(&active_clients),
                    &mut workers,
                );
            }
            Ok(None) => {
                thread::sleep(Duration::from_millis(20));
            }
            Err(_) => {
                thread::sleep(Duration::from_millis(50));
            }
        }
    }

    // Shutdown signaled: every worker wakes within <= 200ms socket timeout and exits cleanly.
    for h in workers {
        let _ = h.join();
    }
}

#[cfg(windows)]
fn run_accept_loop(
    listener: LocalIpcListener,
    vault: Arc<Mutex<VaultSlot>>,
    shutdown: Arc<AtomicBool>,
    app_version: &str,
) {
    let pending: SharedPendingMap = Arc::new(Mutex::new(HashMap::new()));
    let active_clients = Arc::new(AtomicUsize::new(0));
    let mut workers: Vec<JoinHandle<()>> = Vec::new();
    let token = *listener.session_token();

    while !shutdown.load(Ordering::SeqCst) {
        prune_expired_streams(&pending);
        reap_finished_workers(&mut workers);

        match listener.accept_with_shutdown(&shutdown) {
            Ok(Some(stream)) => {
                spawn_client_worker(
                    stream,
                    token,
                    app_version.to_string(),
                    Arc::clone(&vault),
                    Arc::clone(&pending),
                    Arc::clone(&shutdown),
                    Arc::clone(&active_clients),
                    &mut workers,
                );
            }
            Ok(None) => break,
            Err(_) => {
                thread::sleep(Duration::from_millis(50));
            }
        }
    }

    for h in workers {
        let _ = h.join();
    }
}

fn handle_client_stream<S: BoundedIpcStream>(
    stream: &mut S,
    session_token: &[u8; 32],
    app_version: &str,
    vault: &Arc<Mutex<VaultSlot>>,
    pending: &SharedPendingMap,
    shutdown: &AtomicBool,
) {
    let conn_deadline = Instant::now() + CONNECTION_MAX_LIFETIME;
    let hs_deadline = (Instant::now() + HANDSHAKE_DEADLINE).min(conn_deadline);

    if server_handshake_stream(stream, session_token, app_version, hs_deadline, shutdown).is_err() {
        return;
    }

    let mut request_count = 0usize;
    while !shutdown.load(Ordering::SeqCst) {
        let now = Instant::now();
        if now >= conn_deadline || request_count >= MAX_REQUESTS_PER_CONNECTION {
            break;
        }
        prune_expired_streams(pending);

        let frame_deadline = (now + FRAME_READ_DEADLINE).min(conn_deadline);
        let req = match read_json_frame_stream::<_, IpcRequest>(stream, frame_deadline, shutdown) {
            Ok(Some(r)) => r,
            Ok(None) => break,
            Err(cq_protocol::ProtocolError::Timeout) => {
                let write_dl = (Instant::now() + Duration::from_secs(2)).min(conn_deadline);
                let _ = write_wire_frame_stream(
                    stream,
                    &IpcResponse::Error {
                        code: "ipc_timeout".to_string(),
                        message: "IPC request timed out or server shutting down".to_string(),
                    },
                    write_dl,
                    shutdown,
                );
                break;
            }
            Err(err) => {
                let write_dl = (Instant::now() + Duration::from_secs(2)).min(conn_deadline);
                let _ = write_wire_frame_stream(
                    stream,
                    &IpcResponse::Error {
                        code: err.code().to_string(),
                        message: err.to_string(),
                    },
                    write_dl,
                    shutdown,
                );
                break;
            }
        };

        request_count += 1;
        let resp = dispatch_request(req, app_version, vault, pending);
        let write_dl = (Instant::now() + Duration::from_secs(5)).min(conn_deadline);
        if write_wire_frame_stream(stream, &resp, write_dl, shutdown).is_err() {
            break;
        }
    }
}

fn dispatch_request(
    req: IpcRequest,
    app_version: &str,
    vault: &Arc<Mutex<VaultSlot>>,
    pending: &SharedPendingMap,
) -> IpcResponse {
    match req {
        IpcRequest::Ping => handle_ping(app_version, vault),
        IpcRequest::CreateDefaultScope {
            platform,
            display_name,
            user_confirmed,
        } => handle_create_default_scope(&platform, &display_name, user_confirmed, vault),
        IpcRequest::SaveWebCaptureChunk {
            event_id,
            scope_id,
            chunk_index,
            chunk_total,
            payload_sha256,
            chunk_base64,
        } => handle_save_chunk(
            event_id,
            scope_id,
            chunk_index,
            chunk_total,
            payload_sha256,
            chunk_base64,
            vault,
            pending,
        ),
    }
}

fn handle_ping(app_version: &str, vault: &Arc<Mutex<VaultSlot>>) -> IpcResponse {
    let Ok(guard) = vault.lock() else {
        return IpcResponse::Error {
            code: "lock_poisoned".to_string(),
            message: "vault state lock poisoned".to_string(),
        };
    };
    match &*guard {
        VaultSlot::Open(v) => match v.list_account_scope_views() {
            Ok(views) => {
                // Exclude isolated demo scopes so browser captures never target demo archives.
                let scopes = views
                    .into_iter()
                    .filter(|s| !s.is_demo)
                    .map(|s| IpcScopeSummary {
                        id: s.id,
                        platform: s.platform,
                        display_name: s.display_name,
                    })
                    .collect();
                IpcResponse::Pong {
                    protocol_version: IPC_PROTOCOL_VERSION,
                    app_version: app_version.to_string(),
                    vault_ready: true,
                    scopes,
                }
            }
            Err(err) => {
                let ce = CommandError::from_core(err);
                IpcResponse::Error {
                    code: ce.code,
                    message: ce.message,
                }
            }
        },
        VaultSlot::Closed => IpcResponse::Error {
            code: "vault_closed".to_string(),
            message: "ChatQuarry vault is closed".to_string(),
        },
        VaultSlot::Failed(err) => IpcResponse::Error {
            code: err.code.clone(),
            message: err.message.clone(),
        },
    }
}

fn handle_create_default_scope(
    platform: &str,
    display_name: &str,
    user_confirmed: bool,
    vault: &Arc<Mutex<VaultSlot>>,
) -> IpcResponse {
    if !user_confirmed {
        return IpcResponse::Error {
            code: "confirmation_required".to_string(),
            message: "creating a default scope requires explicit user confirmation".to_string(),
        };
    }
    let norm_platform = platform.trim().to_ascii_lowercase();
    // ChatGPT MVP restricts browser IPC scope creation strictly to `"chatgpt"` (EXT-B10).
    if norm_platform != "chatgpt" {
        return IpcResponse::Error {
            code: "unsupported_platform".to_string(),
            message: "browser IPC default scope creation supports chatgpt only in current MVP"
                .to_string(),
        };
    }
    let clean_name = display_name.trim();
    if clean_name.is_empty() || clean_name.chars().count() > 80 {
        return IpcResponse::Error {
            code: "invalid_input".to_string(),
            message: "scope display_name must be 1..=80 characters".to_string(),
        };
    }

    let Ok(mut guard) = vault.lock() else {
        return IpcResponse::Error {
            code: "lock_poisoned".to_string(),
            message: "vault state lock poisoned".to_string(),
        };
    };
    match &mut *guard {
        VaultSlot::Open(v) => match v.create_account_scope(&norm_platform, clean_name, None) {
            Ok(scope) => IpcResponse::ScopeCreated {
                scope: IpcScopeSummary {
                    id: scope.id,
                    platform: scope.platform,
                    display_name: scope.display_name,
                },
            },
            Err(err) => {
                let ce = CommandError::from_core(err);
                IpcResponse::Error {
                    code: ce.code,
                    message: ce.message,
                }
            }
        },
        VaultSlot::Closed => IpcResponse::Error {
            code: "vault_closed".to_string(),
            message: "ChatQuarry vault is closed".to_string(),
        },
        VaultSlot::Failed(err) => IpcResponse::Error {
            code: err.code.clone(),
            message: err.message.clone(),
        },
    }
}

fn canonicalize_uuid(raw: &str) -> Option<String> {
    let s = raw.trim().to_ascii_lowercase();
    if s.len() != 36 {
        return None;
    }
    let bytes = s.as_bytes();
    for (idx, &b) in bytes.iter().enumerate() {
        if matches!(idx, 8 | 13 | 18 | 23) {
            if b != b'-' {
                return None;
            }
        } else if !b.is_ascii_hexdigit() {
            return None;
        }
    }
    Some(s)
}

#[allow(clippy::too_many_arguments)]
fn handle_save_chunk(
    event_id: String,
    scope_id: String,
    chunk_index: u32,
    chunk_total: u32,
    payload_sha256: String,
    chunk_base64: String,
    vault: &Arc<Mutex<VaultSlot>>,
    pending: &SharedPendingMap,
) -> IpcResponse {
    let Some(canonical_event_id) = canonicalize_uuid(&event_id) else {
        return IpcResponse::Error {
            code: "invalid_chunk_metadata".to_string(),
            message: "outer chunk event_id must be a canonical UUID".to_string(),
        };
    };
    let scope_clean = scope_id.trim().to_string();
    let sha_clean = payload_sha256.trim().to_ascii_lowercase();

    if scope_clean.is_empty()
        || chunk_total == 0
        || chunk_total > MAX_CHUNK_COUNT
        || chunk_index >= chunk_total
        || sha_clean.len() != 64
        || !sha_clean.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return IpcResponse::Error {
            code: "invalid_chunk_metadata".to_string(),
            message: "invalid chunk index, total, scope, or sha256 metadata".to_string(),
        };
    }

    let decoded = match decode_base64_strict(&chunk_base64) {
        Ok(b) => b,
        Err(err) => {
            if let Ok(mut map) = pending.lock() {
                map.remove(&(scope_clean, canonical_event_id));
            }
            return IpcResponse::Error {
                code: err.code().to_string(),
                message: err.to_string(),
            };
        }
    };

    // Enforce exact 180 KiB raw chunk bound independently on server (EXT-N08).
    if decoded.len() > MAX_RAW_CHUNK_BYTES {
        if let Ok(mut map) = pending.lock() {
            map.remove(&(scope_clean, canonical_event_id));
        }
        return IpcResponse::Error {
            code: "security_limit_exceeded".to_string(),
            message: "single chunk decoded bytes exceed 180 KiB limit".to_string(),
        };
    }

    // Scope-qualified pending stream key prevents cross-scope event_id collisions (EXT-B07).
    let stream_key: StreamKey = (scope_clean.clone(), canonical_event_id.clone());

    let finished = {
        let Ok(mut map) = pending.lock() else {
            return IpcResponse::Error {
                code: "lock_poisoned".to_string(),
                message: "pending chunk state lock poisoned".to_string(),
            };
        };

        let now = Instant::now();
        map.retain(|_, s| now.duration_since(s.last_activity) < STREAM_IDLE_TTL);

        if !map.contains_key(&stream_key) {
            if map.len() >= MAX_PENDING_STREAMS {
                return IpcResponse::Error {
                    code: "ipc_queue_full".to_string(),
                    message: "too many concurrent capture streams; please retry".to_string(),
                };
            }
            map.insert(
                stream_key.clone(),
                PendingCaptureStream {
                    scope_id: scope_clean,
                    canonical_event_id: canonical_event_id.clone(),
                    chunk_total,
                    expected_sha256: sha_clean.clone(),
                    chunks: vec![None; chunk_total as usize],
                    received_count: 0,
                    total_bytes: 0,
                    last_activity: now,
                },
            );
        }

        let entry = map.get_mut(&stream_key).expect("inserted");
        if entry.chunk_total != chunk_total || entry.expected_sha256 != sha_clean {
            map.remove(&stream_key);
            return IpcResponse::Error {
                code: "chunk_stream_mismatch".to_string(),
                message: "inconsistent metadata across chunks for the same event_id".to_string(),
            };
        }

        let idx = chunk_index as usize;
        if entry.chunks[idx].is_some() {
            map.remove(&stream_key);
            return IpcResponse::Error {
                code: "duplicate_chunk_index".to_string(),
                message: "duplicate chunk index received for capture stream".to_string(),
            };
        }

        let new_total = entry.total_bytes.saturating_add(decoded.len());
        if new_total > MAX_EVENT_BYTES {
            map.remove(&stream_key);
            return IpcResponse::Error {
                code: "security_limit_exceeded".to_string(),
                message: "reassembled capture payload exceeds 8 MiB limit".to_string(),
            };
        }

        entry.total_bytes = new_total;
        entry.chunks[idx] = Some(decoded);
        entry.received_count += 1;
        entry.last_activity = now;

        if entry.received_count < entry.chunk_total {
            return IpcResponse::ChunkAck {
                event_id: canonical_event_id,
                chunk_index,
                chunk_total,
            };
        }

        map.remove(&stream_key).expect("present")
    };

    let mut full_payload = Vec::with_capacity(finished.total_bytes);
    for slot in finished.chunks {
        match slot {
            Some(bytes) => full_payload.extend_from_slice(&bytes),
            None => {
                return IpcResponse::Error {
                    code: "incomplete_chunk_stream".to_string(),
                    message: "missing chunk during payload reassembly".to_string(),
                };
            }
        }
    }

    let actual_sha = sha256_hex(&full_payload);
    if !ct_eq(actual_sha.as_bytes(), finished.expected_sha256.as_bytes()) {
        return IpcResponse::Error {
            code: "payload_checksum_mismatch".to_string(),
            message: "reassembled capture SHA-256 does not match declared payload_sha256"
                .to_string(),
        };
    }

    let Ok(mut guard) = vault.lock() else {
        return IpcResponse::Error {
            code: "lock_poisoned".to_string(),
            message: "vault state lock poisoned".to_string(),
        };
    };

    match &mut *guard {
        VaultSlot::Open(v) => match v.ingest_web_capture_with_expected_event_id(
            &full_payload,
            &finished.scope_id,
            Some(&finished.canonical_event_id),
            &IngestLimits::default(),
        ) {
            Ok(report) => IpcResponse::SaveCommitted { report },
            Err(err) => {
                let ce = CommandError::from_core(err);
                IpcResponse::Error {
                    code: ce.code,
                    message: ce.message,
                }
            }
        },
        VaultSlot::Closed => IpcResponse::Error {
            code: "vault_closed".to_string(),
            message: "ChatQuarry vault is closed".to_string(),
        },
        VaultSlot::Failed(err) => IpcResponse::Error {
            code: err.code.clone(),
            message: err.message.clone(),
        },
    }
}
