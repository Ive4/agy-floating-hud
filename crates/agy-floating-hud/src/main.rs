#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

use std::path::PathBuf;
use std::process::ExitCode;

use hud_core::{run_hook_cli, snapshot_once, HudPaths};
use hud_render::render_headless_gallery;
use serde_json::json;

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn print_help() {
    println!(
        "agy-floating-hud {VERSION}\n\
         Cross-platform Antigravity Floating HUD & native lifecycle hook.\n\
         \n\
         USAGE:\n\
         \tagy-floating-hud [COMMAND]\n\
         \n\
         COMMANDS:\n\
         \trun                      Launch the native desktop Floating HUD (default)\n\
         \thook                     Process Antigravity lifecycle hook JSON on stdin (fail-open)\n\
         \tstatus                   Print JSON diagnostic summary of paths, settings, and live sessions\n\
         \t--headless-dump [DIR]    Render headless PNG gallery (default: <temp>/agy-floating-hud-headless)\n\
         \t-V, --version            Print version information\n\
         \t-h, --help               Print this help message"
    );
}

fn run_status() -> ExitCode {
    let paths = HudPaths::resolve();
    let snapshot = snapshot_once(&paths, false);
    let summary = json!({
        "version": VERSION,
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "paths": {
            "appDataDir": paths.app_data_dir,
            "pluginDataDir": paths.plugin_data_dir,
            "summariesDb": paths.summaries_db,
            "conversationsDir": paths.conversations_dir,
            "settingsFile": paths.settings_file,
            "hudStateFile": paths.hud_state_file,
            "helperStatusFile": paths.helper_status_file,
            "navRequestFile": paths.nav_request_file,
            "fastBridgeFile": paths.fast_bridge_file,
            "lockFile": paths.lock_file,
        },
        "settings": snapshot.settings,
        "sessionSummary": {
            "total": snapshot.sessions.len(),
            "active": snapshot.active_count(),
            "waiting": snapshot.waiting_count(),
            "clearable": snapshot.clearable_count(),
        },
        "sessions": snapshot.sessions,
        "generatedAt": snapshot.generated_at,
    });
    match serde_json::to_string_pretty(&summary) {
        Ok(text) => {
            println!("{text}");
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("agy-floating-hud: failed to serialize status JSON: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run_headless_dump(dir_arg: Option<String>) -> ExitCode {
    let out_dir = dir_arg
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("agy-floating-hud-headless"));

    match render_headless_gallery(&out_dir) {
        Ok(files) => {
            let summary = json!({
                "ok": true,
                "outputDir": out_dir,
                "count": files.len(),
                "files": files,
            });
            match serde_json::to_string_pretty(&summary) {
                Ok(text) => println!("{text}"),
                Err(_) => println!(
                    "rendered {} headless PNGs to {}",
                    files.len(),
                    out_dir.display()
                ),
            }
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("agy-floating-hud: headless render failed: {err}");
            ExitCode::FAILURE
        }
    }
}

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let Some(first) = args.next() else {
        return match hud_platform::run_hud() {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("agy-floating-hud: {err}");
                ExitCode::FAILURE
            }
        };
    };

    match first.as_str() {
        "run" => match hud_platform::run_hud() {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("agy-floating-hud: {err}");
                ExitCode::FAILURE
            }
        },
        "hook" => {
            // Hook must always fail-open with exit code 0
            let _ = run_hook_cli();
            ExitCode::SUCCESS
        }
        "status" => run_status(),
        "--headless-dump" | "headless-dump" => run_headless_dump(args.next()),
        "--version" | "-V" => {
            println!("agy-floating-hud {VERSION}");
            ExitCode::SUCCESS
        }
        "--help" | "-h" => {
            print_help();
            ExitCode::SUCCESS
        }
        other => {
            eprintln!("agy-floating-hud: unknown argument '{other}'\nRun with --help for usage.");
            ExitCode::from(2)
        }
    }
}
