//! `cq-native-host` CLI entrypoint:
//! - Default (no subcommand, or Chrome-passed `chrome-extension://...` arg): runs Native Messaging
//!   stdio relay loop to ChatQuarry Desktop's authenticated local IPC server.
//! - `register --browser <chrome|edge> --extension-id <id>`: writes current-user host manifest
//!   (and HKCU registry key on Windows).
//! - `unregister --browser <chrome|edge>`: removes ChatQuarry's current-user host manifest
//!   (and HKCU registry key on Windows).

use std::io;
use std::path::PathBuf;
use std::process::ExitCode;

use cq_native_host::{
    register_host_for_browser, relay_stdio_session, resolve_runtime_dir,
    unregister_host_for_browser, validate_browser_origin_arg, SupportedBrowser,
};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();

    if matches!(args.get(1).map(String::as_str), Some("register")) {
        return run_register(&args[2..]);
    }
    if matches!(args.get(1).map(String::as_str), Some("unregister")) {
        return run_unregister(&args[2..]);
    }

    // Defensive check on Chrome/Edge-passed origin argument (EXT-N02).
    if let Some(origin_arg) = args.get(1) {
        if let Err(e) = validate_browser_origin_arg(origin_arg) {
            eprintln!("cq-native-host rejected invalid origin argument: {e}");
            return ExitCode::from(2);
        }
    }

    let runtime_dir = match resolve_runtime_dir() {
        Ok(d) => d,
        Err(e) => {
            eprintln!("cq-native-host failed resolving runtime dir: {e}");
            return ExitCode::from(1);
        }
    };

    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = stdin.lock();
    let mut writer = stdout.lock();

    if let Err(e) = relay_stdio_session(&mut reader, &mut writer, &runtime_dir) {
        eprintln!("cq-native-host session error: {e}");
        return ExitCode::from(1);
    }
    ExitCode::SUCCESS
}

fn run_register(args: &[String]) -> ExitCode {
    let mut browser = None;
    let mut ext_id = None;
    let mut binary_override: Option<PathBuf> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--browser" if i + 1 < args.len() => {
                browser = Some(args[i + 1].clone());
                i += 2;
            }
            "--extension-id" if i + 1 < args.len() => {
                ext_id = Some(args[i + 1].clone());
                i += 2;
            }
            "--host-path" if i + 1 < args.len() => {
                binary_override = Some(PathBuf::from(&args[i + 1]));
                i += 2;
            }
            other => {
                eprintln!("Unknown argument: {other}");
                return ExitCode::from(2);
            }
        }
    }

    let Some(browser_raw) = browser else {
        eprintln!(
            "Usage: cq-native-host register --browser <chrome|edge> --extension-id <32-char-id>"
        );
        return ExitCode::from(2);
    };
    let Some(ext_id_val) = ext_id else {
        eprintln!("Missing --extension-id");
        return ExitCode::from(2);
    };

    let parsed_browser = match SupportedBrowser::parse(&browser_raw) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(2);
        }
    };

    let host_bin = match binary_override {
        Some(p) => p,
        None => match std::env::current_exe() {
            Ok(p) => p,
            Err(e) => {
                eprintln!("Failed resolving current executable path: {e}");
                return ExitCode::from(1);
            }
        },
    };

    match register_host_for_browser(parsed_browser, &ext_id_val, &host_bin) {
        Ok(path) => {
            println!(
                "Registered ChatQuarry Native Messaging host for {} at: {}",
                parsed_browser.as_str(),
                path.display()
            );
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("Registration failed: {e}");
            ExitCode::from(1)
        }
    }
}

fn run_unregister(args: &[String]) -> ExitCode {
    let mut browser = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--browser" if i + 1 < args.len() => {
                browser = Some(args[i + 1].clone());
                i += 2;
            }
            other => {
                eprintln!("Unknown argument: {other}");
                return ExitCode::from(2);
            }
        }
    }

    let Some(browser_raw) = browser else {
        eprintln!("Usage: cq-native-host unregister --browser <chrome|edge>");
        return ExitCode::from(2);
    };
    let parsed_browser = match SupportedBrowser::parse(&browser_raw) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(2);
        }
    };

    match unregister_host_for_browser(parsed_browser) {
        Ok(true) => {
            println!(
                "Removed ChatQuarry Native Messaging registration for {}.",
                parsed_browser.as_str()
            );
            ExitCode::SUCCESS
        }
        Ok(false) => {
            println!(
                "No ChatQuarry Native Messaging registration was present for {}.",
                parsed_browser.as_str()
            );
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("Unregistration failed: {e}");
            ExitCode::from(1)
        }
    }
}
