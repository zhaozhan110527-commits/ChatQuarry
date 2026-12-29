//! Thin Chrome/Edge Native Messaging host relay & current-user manifest registrar.
//!
//! Security invariants (FRAMEWORK_V2 §7):
//! - NEVER links `rusqlite`, NEVER opens `archive.sqlite3`, NEVER reads `.cq-keys`.
//! - NEVER writes a plaintext background spool when ChatQuarry Desktop is closed; returns
//!   explicit `desktop_not_running` so the extension can offer a user-triggered fallback download.
//! - Authenticates to ChatQuarry Desktop via mutual HMAC-SHA256 challenge-response over the
//!   owner-only local IPC endpoint inside `.cq-runtime/`.
//! - Manifest registration modifies ONLY `app.chatquarry.native_host.json` for the current user
//!   and strictly validates the 32-character Chromium extension ID (`^[a-p]{32}$`).

use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use cq_protocol::{
    client_handshake, connect_desktop_ipc, default_runtime_dir, is_valid_chromium_extension_id,
    read_json_frame, read_session_token, reject_if_symlink, write_wire_frame, IpcRequest,
    IpcResponse, ProtocolError, NATIVE_HOST_NAME,
};
use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SupportedBrowser {
    Chrome,
    Edge,
}

impl SupportedBrowser {
    pub fn parse(s: &str) -> Result<Self, ProtocolError> {
        match s.trim().to_ascii_lowercase().as_str() {
            "chrome" => Ok(Self::Chrome),
            "edge" => Ok(Self::Edge),
            _ => Err(ProtocolError::InvalidInput(
                "unsupported browser (expected chrome or edge)",
            )),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Chrome => "chrome",
            Self::Edge => "edge",
        }
    }
}

#[derive(Debug, Serialize)]
struct NativeMessagingManifest {
    name: String,
    description: String,
    path: String,
    #[serde(rename = "type")]
    host_type: String,
    allowed_origins: Vec<String>,
}

/// Resolves the active `.cq-runtime` directory (test/debug builds honor `CHATQUARRY_RUNTIME_DIR`).
pub fn resolve_runtime_dir() -> Result<PathBuf, ProtocolError> {
    #[cfg(any(test, debug_assertions))]
    if let Ok(custom) = std::env::var("CHATQUARRY_RUNTIME_DIR") {
        let trimmed = custom.trim();
        if !trimmed.is_empty() {
            return Ok(PathBuf::from(trimmed));
        }
    }
    default_runtime_dir()
}

/// Resolves the current-user `NativeMessagingHosts` directory for Chrome or Edge.
pub fn default_native_messaging_hosts_dir(
    browser: SupportedBrowser,
) -> Result<PathBuf, ProtocolError> {
    let base = directories::BaseDirs::new().ok_or(ProtocolError::Io {
        kind: io::ErrorKind::NotFound,
        context: "resolve_user_base_dirs",
    })?;

    #[cfg(target_os = "macos")]
    {
        let app_support = base.data_local_dir();
        let sub = match browser {
            SupportedBrowser::Chrome => "Google/Chrome/NativeMessagingHosts",
            SupportedBrowser::Edge => "Microsoft Edge/NativeMessagingHosts",
        };
        Ok(app_support.join(sub))
    }

    #[cfg(target_os = "linux")]
    {
        let config = base.config_dir();
        let sub = match browser {
            SupportedBrowser::Chrome => "google-chrome/NativeMessagingHosts",
            SupportedBrowser::Edge => "microsoft-edge/NativeMessagingHosts",
        };
        Ok(config.join(sub))
    }

    #[cfg(target_os = "windows")]
    {
        let local = base.data_local_dir();
        let sub = match browser {
            SupportedBrowser::Chrome => "ChatQuarry\\NativeMessagingHosts\\Chrome",
            SupportedBrowser::Edge => "ChatQuarry\\NativeMessagingHosts\\Edge",
        };
        Ok(local.join(sub))
    }
}

/// Atomically writes `app.chatquarry.native_host.json` inside `hosts_dir`, modifying ONLY
/// ChatQuarry's own manifest file and refusing symlinks or invalid extension IDs.
pub fn register_manifest_in_dir(
    hosts_dir: &Path,
    extension_id: &str,
    host_binary_path: &Path,
) -> Result<PathBuf, ProtocolError> {
    let ext_id = extension_id.trim();
    if !is_valid_chromium_extension_id(ext_id) {
        return Err(ProtocolError::InvalidInput(
            "invalid chromium extension id (expected 32 lowercase chars a-p)",
        ));
    }

    reject_if_symlink(host_binary_path)?;
    if !host_binary_path.is_absolute() {
        return Err(ProtocolError::InvalidInput(
            "host binary path must be absolute",
        ));
    }
    let host_str = host_binary_path
        .to_str()
        .ok_or(ProtocolError::InvalidInput(
            "host binary path is not valid utf-8",
        ))?;
    if host_str.contains('\n') || host_str.contains('\r') || host_str.contains('\0') {
        return Err(ProtocolError::InvalidInput(
            "host binary path contains control characters",
        ));
    }

    reject_if_symlink(hosts_dir)?;
    fs::create_dir_all(hosts_dir).map_err(|e| ProtocolError::from_io(&e, "create_nm_hosts_dir"))?;
    reject_if_symlink(hosts_dir)?;

    let manifest_path = hosts_dir.join(format!("{NATIVE_HOST_NAME}.json"));
    reject_if_symlink(&manifest_path)?;

    let manifest = NativeMessagingManifest {
        name: NATIVE_HOST_NAME.to_string(),
        description: "ChatQuarry local archive native messaging relay (no direct database access)"
            .to_string(),
        path: host_str.to_string(),
        host_type: "stdio".to_string(),
        allowed_origins: vec![format!("chrome-extension://{ext_id}/")],
    };
    let json_bytes =
        serde_json::to_vec_pretty(&manifest).map_err(|_| ProtocolError::MalformedMessage)?;

    let tmp_path = hosts_dir.join(format!(".{NATIVE_HOST_NAME}.{}.tmp", std::process::id()));
    reject_if_symlink(&tmp_path)?;
    {
        let mut f = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&tmp_path)
            .map_err(|e| ProtocolError::from_io(&e, "write_tmp_nm_manifest"))?;
        f.write_all(&json_bytes)
            .map_err(|e| ProtocolError::from_io(&e, "write_nm_manifest_bytes"))?;
        f.sync_all()
            .map_err(|e| ProtocolError::from_io(&e, "sync_nm_manifest"))?;
    }
    fs::rename(&tmp_path, &manifest_path)
        .map_err(|e| ProtocolError::from_io(&e, "rename_nm_manifest"))?;

    Ok(manifest_path)
}

/// Validates an optional `chrome-extension://<id>/` origin argument passed by Chromium (EXT-N02).
pub fn validate_browser_origin_arg(arg: &str) -> Result<(), ProtocolError> {
    let trimmed = arg.trim();
    if let Some(rest) = trimmed.strip_prefix("chrome-extension://") {
        let ext_id = rest.strip_suffix('/').unwrap_or(rest);
        if is_valid_chromium_extension_id(ext_id) {
            return Ok(());
        }
        return Err(ProtocolError::InvalidInput(
            "invalid chrome-extension origin argument",
        ));
    }
    Ok(())
}

/// Registers the Native Messaging host manifest AND, on Windows, writes the required
/// `HKCU\Software\<Browser>\NativeMessagingHosts\app.chatquarry.native_host` default value (EXT-B11).
pub fn register_host_for_browser(
    browser: SupportedBrowser,
    extension_id: &str,
    host_binary: &Path,
) -> Result<PathBuf, ProtocolError> {
    let hosts_dir = default_native_messaging_hosts_dir(browser)?;
    let manifest_path = register_manifest_in_dir(&hosts_dir, extension_id, host_binary)?;
    #[cfg(target_os = "windows")]
    {
        if let Err(err) = register_windows_hkcu_key(browser, &manifest_path) {
            let _ = unregister_manifest_in_dir(&hosts_dir);
            return Err(err);
        }
    }
    Ok(manifest_path)
}

/// Unregisters the Native Messaging host manifest AND, on Windows, removes ONLY
/// ChatQuarry's `HKCU\...\NativeMessagingHosts\app.chatquarry.native_host` registry key (EXT-B11).
pub fn unregister_host_for_browser(browser: SupportedBrowser) -> Result<bool, ProtocolError> {
    let hosts_dir = default_native_messaging_hosts_dir(browser)?;
    let removed_file = unregister_manifest_in_dir(&hosts_dir)?;
    #[cfg(target_os = "windows")]
    let removed_reg = unregister_windows_hkcu_key(browser)?;
    #[cfg(not(target_os = "windows"))]
    let removed_reg = false;
    Ok(removed_file || removed_reg)
}

#[cfg(target_os = "windows")]
fn windows_registry_subkey(browser: SupportedBrowser) -> String {
    match browser {
        SupportedBrowser::Chrome => {
            format!(r"Software\Google\Chrome\NativeMessagingHosts\{NATIVE_HOST_NAME}")
        }
        SupportedBrowser::Edge => {
            format!(r"Software\Microsoft\Edge\NativeMessagingHosts\{NATIVE_HOST_NAME}")
        }
    }
}

#[cfg(target_os = "windows")]
fn register_windows_hkcu_key(
    browser: SupportedBrowser,
    manifest_path: &Path,
) -> Result<(), ProtocolError> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_WRITE,
        REG_OPTION_NON_VOLATILE, REG_SZ,
    };

    let subkey_str = windows_registry_subkey(browser);
    let wide_subkey: Vec<u16> = OsStr::new(&subkey_str)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let wide_val: Vec<u16> = manifest_path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    let mut hkey: HKEY = std::ptr::null_mut();
    let status = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            wide_subkey.as_ptr(),
            0,
            std::ptr::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            std::ptr::null(),
            &mut hkey,
            std::ptr::null_mut(),
        )
    };
    if status != ERROR_SUCCESS {
        return Err(ProtocolError::Io {
            kind: io::ErrorKind::PermissionDenied,
            context: "windows_reg_create_native_host_key",
        });
    }

    let set_status = unsafe {
        RegSetValueExW(
            hkey,
            std::ptr::null(), // Default (unnamed) REG_SZ value
            0,
            REG_SZ,
            wide_val.as_ptr() as *const u8,
            (wide_val.len() * 2) as u32,
        )
    };
    unsafe { RegCloseKey(hkey) };

    if set_status != ERROR_SUCCESS {
        return Err(ProtocolError::Io {
            kind: io::ErrorKind::PermissionDenied,
            context: "windows_reg_set_native_host_manifest_path",
        });
    }
    Ok(())
}

#[cfg(target_os = "windows")]
fn unregister_windows_hkcu_key(browser: SupportedBrowser) -> Result<bool, ProtocolError> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
    use windows_sys::Win32::System::Registry::{RegDeleteKeyW, HKEY_CURRENT_USER};

    let subkey_str = windows_registry_subkey(browser);
    let wide_subkey: Vec<u16> = OsStr::new(&subkey_str)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    let status = unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, wide_subkey.as_ptr()) };
    if status == ERROR_SUCCESS {
        Ok(true)
    } else if status == ERROR_FILE_NOT_FOUND {
        Ok(false)
    } else {
        Err(ProtocolError::Io {
            kind: io::ErrorKind::PermissionDenied,
            context: "windows_reg_delete_native_host_key",
        })
    }
}

/// Removes ONLY `app.chatquarry.native_host.json` inside `hosts_dir`, leaving all other hosts untouched.
pub fn unregister_manifest_in_dir(hosts_dir: &Path) -> Result<bool, ProtocolError> {
    reject_if_symlink(hosts_dir)?;
    let manifest_path = hosts_dir.join(format!("{NATIVE_HOST_NAME}.json"));
    reject_if_symlink(&manifest_path)?;
    match fs::remove_file(&manifest_path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(ProtocolError::from_io(&e, "remove_nm_manifest")),
    }
}

/// Relays length-prefixed Native Messaging frames from `reader` (Chrome stdin) to the
/// authenticated ChatQuarry Desktop local IPC server and writes structured responses to `writer`.
///
/// Reuses one authenticated Desktop IPC connection across chunked `SaveWebCaptureChunk` frames
/// and always returns explicit errors (never silent success, never writes any offline spool).
pub fn relay_stdio_session<R: Read, W: Write>(
    reader: &mut R,
    writer: &mut W,
    runtime_dir: &Path,
) -> Result<(), ProtocolError> {
    let mut desktop_conn = None;

    loop {
        let req: IpcRequest = match read_json_frame(reader) {
            Ok(Some(r)) => r,
            Ok(None) => break, // Browser closed native port cleanly.
            Err(err) => {
                let _ = write_wire_frame(
                    writer,
                    &IpcResponse::Error {
                        code: err.code().to_string(),
                        message: err.to_string(),
                    },
                );
                break;
            }
        };

        // Ensure we have an authenticated local IPC connection to ChatQuarry Desktop.
        if desktop_conn.is_none() {
            match open_authenticated_desktop_conn(runtime_dir) {
                Ok(conn) => desktop_conn = Some(conn),
                Err(err) => {
                    write_wire_frame(
                        writer,
                        &IpcResponse::Error {
                            code: err.code().to_string(),
                            message: err.to_string(),
                        },
                    )?;
                    continue;
                }
            }
        }

        let conn = desktop_conn.as_mut().expect("connected");
        let relay_res: Result<IpcResponse, ProtocolError> = (|| {
            write_wire_frame(conn, &req)?;
            match read_json_frame::<_, IpcResponse>(conn)? {
                Some(resp) => Ok(resp),
                None => Err(ProtocolError::UnexpectedEof),
            }
        })();

        match relay_res {
            Ok(resp) => {
                write_wire_frame(writer, &resp)?;
            }
            Err(err) => {
                // Drop broken desktop connection and report explicit failure.
                desktop_conn = None;
                write_wire_frame(
                    writer,
                    &IpcResponse::Error {
                        code: err.code().to_string(),
                        message: err.to_string(),
                    },
                )?;
            }
        }
    }

    Ok(())
}

#[cfg(unix)]
fn open_authenticated_desktop_conn(
    runtime_dir: &Path,
) -> Result<std::os::unix::net::UnixStream, ProtocolError> {
    let token = read_session_token(runtime_dir)?;
    let mut stream = connect_desktop_ipc(runtime_dir)?;
    let _app_ver = client_handshake(&mut stream, &token)?;
    Ok(stream)
}

#[cfg(windows)]
fn open_authenticated_desktop_conn(
    runtime_dir: &Path,
) -> Result<cq_protocol::WindowsOverlappedPipe, ProtocolError> {
    let token = read_session_token(runtime_dir)?;
    let mut stream = connect_desktop_ipc(runtime_dir)?;
    let _app_ver = client_handshake(&mut stream, &token)?;
    Ok(stream)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use tempfile::TempDir;

    #[test]
    fn register_and_unregister_validate_extension_id_and_preserve_other_hosts() {
        let tmp = TempDir::new().unwrap();
        let hosts_dir = tmp.path().join("NativeMessagingHosts");
        fs::create_dir_all(&hosts_dir).unwrap();
        let other = hosts_dir.join("com.example.other.json");
        fs::write(&other, b"{\"name\":\"other\"}").unwrap();

        let fake_bin = tmp.path().join("cq-native-host");
        fs::write(&fake_bin, b"bin").unwrap();

        // Invalid extension IDs rejected cleanly.
        assert!(register_manifest_in_dir(&hosts_dir, "too-short", &fake_bin).is_err());
        assert!(register_manifest_in_dir(
            &hosts_dir,
            "ZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZ",
            &fake_bin
        )
        .is_err());

        let ext_id = "abcdefghijklmnopabcdefghijklmnop";
        let manifest_path = register_manifest_in_dir(&hosts_dir, ext_id, &fake_bin).unwrap();
        assert!(manifest_path.is_file());
        let parsed: serde_json::Value =
            serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
        assert_eq!(parsed["name"], NATIVE_HOST_NAME);
        assert_eq!(
            parsed["allowed_origins"][0],
            format!("chrome-extension://{ext_id}/")
        );

        assert!(unregister_manifest_in_dir(&hosts_dir).unwrap());
        assert!(!manifest_path.exists());
        assert!(!unregister_manifest_in_dir(&hosts_dir).unwrap());
        // Other browser host manifests untouched!
        assert!(other.is_file());
    }

    #[test]
    fn offline_desktop_returns_explicit_desktop_not_running_and_writes_no_spool() {
        let tmp = TempDir::new().unwrap();
        let runtime_dir = tmp.path().join(".cq-runtime");

        let mut stdin_bytes = Vec::new();
        write_wire_frame(&mut stdin_bytes, &IpcRequest::Ping).unwrap();
        let mut reader = Cursor::new(stdin_bytes);
        let mut stdout_bytes = Vec::new();

        relay_stdio_session(&mut reader, &mut stdout_bytes, &runtime_dir).unwrap();

        let mut out_cursor = Cursor::new(stdout_bytes);
        let resp: IpcResponse = read_json_frame(&mut out_cursor).unwrap().unwrap();
        match resp {
            IpcResponse::Error { code, .. } => assert_eq!(code, "desktop_not_running"),
            other => panic!("expected desktop_not_running error, got {other:?}"),
        }
        // Zero offline spool files created!
        assert!(!runtime_dir.exists());
    }

    #[test]
    fn validate_browser_origin_arg_accepts_valid_and_rejects_malformed() {
        assert!(validate_browser_origin_arg(
            "chrome-extension://abcdefghijklmnopabcdefghijklmnop/"
        )
        .is_ok());
        assert!(validate_browser_origin_arg("chrome-extension://bad-short/").is_err());
        assert!(validate_browser_origin_arg(
            "chrome-extension://ZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZ/"
        )
        .is_err());
    }
}
