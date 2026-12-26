use std::fs;
use std::io::Write;
use std::process::{Command, Stdio};

use serde_json::{json, Value};
use tempfile::TempDir;

fn bin_path() -> &'static str {
    env!("CARGO_BIN_EXE_agy-floating-hud")
}

#[test]
fn cli_version_and_help_succeed() {
    let ver = Command::new(bin_path())
        .arg("--version")
        .output()
        .expect("run --version");
    assert!(ver.status.success());
    let ver_out = String::from_utf8_lossy(&ver.stdout);
    assert!(ver_out.contains("agy-floating-hud"));

    let short_ver = Command::new(bin_path()).arg("-V").output().expect("run -V");
    assert!(short_ver.status.success());
    assert_eq!(ver_out, String::from_utf8_lossy(&short_ver.stdout));

    let help = Command::new(bin_path())
        .arg("--help")
        .output()
        .expect("run --help");
    assert!(help.status.success());
    let help_out = String::from_utf8_lossy(&help.stdout);
    assert!(help_out.contains("--headless-dump"));
    assert!(help_out.contains("hook"));
    assert!(help_out.contains("status"));
}

#[test]
fn cli_hook_updates_hud_state_and_fails_open() {
    let tmp = TempDir::new().unwrap();
    let app_dir = tmp.path().join("app");
    let plugin_dir = tmp.path().join("plugin");
    fs::create_dir_all(&app_dir).unwrap();
    fs::create_dir_all(&plugin_dir).unwrap();

    // 1. PreInvocation event -> stdout "{}" and exit 0, writes hud_state.json
    let pre_payload = json!({
        "hookEventName": "PreInvocation",
        "conversationId": "conv-cli-integration-1",
        "workspacePaths": ["/workspace/agy-floating-hud"],
        "lastUserInput": "<USER_REQUEST>\n测试 CLI 集成\n</USER_REQUEST>"
    });
    let mut child = Command::new(bin_path())
        .arg("hook")
        .env("AGY_DESKTOP_DATA_DIR", &app_dir)
        .env("PLUGIN_DATA", &plugin_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn hook PreInvocation");
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(pre_payload.to_string().as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "{}");

    let state_path = plugin_dir.join("hud_state.json");
    assert!(state_path.is_file());
    let state: Value = serde_json::from_slice(&fs::read(&state_path).unwrap()).unwrap();
    assert_eq!(
        state["sessions"]["conv-cli-integration-1"]["phase"],
        "thinking"
    );
    assert_eq!(
        state["sessions"]["conv-cli-integration-1"]["lastUserInput"],
        "测试 CLI 集成"
    );

    // 2. Stop event -> stdout {"decision":"allow"} and exit 0
    let stop_payload = json!({
        "hookEventName": "Stop",
        "conversationId": "conv-cli-integration-1",
        "terminationReason": "NO_TOOL_CALL",
        "fullyIdle": true
    });
    let mut stop_child = Command::new(bin_path())
        .arg("hook")
        .env("AGY_DESKTOP_DATA_DIR", &app_dir)
        .env("PLUGIN_DATA", &plugin_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn hook Stop");
    stop_child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(stop_payload.to_string().as_bytes())
        .unwrap();
    let stop_out = stop_child.wait_with_output().unwrap();
    assert!(stop_out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&stop_out.stdout).trim(),
        r#"{"decision":"allow"}"#
    );

    let state2: Value = serde_json::from_slice(&fs::read(&state_path).unwrap()).unwrap();
    assert_eq!(
        state2["sessions"]["conv-cli-integration-1"]["phase"],
        "completed"
    );

    // 3. Malformed stdin -> still fails open with exit 0 and "{}"
    let mut bad_child = Command::new(bin_path())
        .arg("hook")
        .env("AGY_DESKTOP_DATA_DIR", &app_dir)
        .env("PLUGIN_DATA", &plugin_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn hook malformed");
    bad_child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"not-valid-json{{{")
        .unwrap();
    let bad_out = bad_child.wait_with_output().unwrap();
    assert!(bad_out.status.success());
    assert_eq!(String::from_utf8_lossy(&bad_out.stdout).trim(), "{}");
}

#[test]
fn cli_status_prints_valid_json_summary() {
    let tmp = TempDir::new().unwrap();
    let app_dir = tmp.path().join("app");
    let plugin_dir = tmp.path().join("plugin");
    fs::create_dir_all(&app_dir).unwrap();
    fs::create_dir_all(&plugin_dir).unwrap();

    // Seed settings.json with legacy "pine" theme to verify migration + status JSON reporting
    fs::write(
        plugin_dir.join("settings.json"),
        r#"{"theme":"pine","opacity":0.75,"styleMode":"aurora"}"#,
    )
    .unwrap();

    let status = Command::new(bin_path())
        .arg("status")
        .env("AGY_DESKTOP_DATA_DIR", &app_dir)
        .env("PLUGIN_DATA", &plugin_dir)
        .output()
        .expect("run status");
    assert!(status.status.success());

    let parsed: Value = serde_json::from_slice(&status.stdout).expect("valid status json");
    assert_eq!(
        parsed["paths"]["pluginDataDir"],
        plugin_dir.to_string_lossy().as_ref()
    );
    assert_eq!(
        parsed["paths"]["appDataDir"],
        app_dir.to_string_lossy().as_ref()
    );
    assert_eq!(parsed["settings"]["theme"], "bamboo");
    assert_eq!(parsed["settings"]["styleMode"], "aurora");
    assert_eq!(parsed["settings"]["opacity"], 0.75);
    assert_eq!(parsed["sessionSummary"]["total"], 0);
    assert!(parsed["sessions"].is_array());
}

#[test]
fn cli_headless_dump_works_with_and_without_explicit_directory() {
    // 1. With explicit directory argument
    let tmp = TempDir::new().unwrap();
    let explicit_dir = tmp.path().join("gallery_explicit");
    let out_explicit = Command::new(bin_path())
        .args(["--headless-dump", explicit_dir.to_str().unwrap()])
        .output()
        .expect("run --headless-dump <dir>");
    assert!(
        out_explicit.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out_explicit.stderr)
    );
    let parsed_explicit: Value =
        serde_json::from_slice(&out_explicit.stdout).expect("valid dump summary json");
    assert_eq!(parsed_explicit["ok"], true);
    let count = parsed_explicit["count"].as_u64().unwrap();
    assert!(count >= 20, "expected >=20 rendered PNGs, got {count}");
    assert!(explicit_dir.join("collapsed_e05.png").is_file());
    assert!(explicit_dir.join("expanded_classic.png").is_file());

    // 2. Without explicit directory argument (matches .github/workflows/ci.yml!)
    let out_default = Command::new(bin_path())
        .arg("--headless-dump")
        .output()
        .expect("run --headless-dump without dir");
    assert!(
        out_default.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out_default.stderr)
    );
    let parsed_default: Value =
        serde_json::from_slice(&out_default.stdout).expect("valid default dump summary json");
    assert_eq!(parsed_default["ok"], true);
    let default_dir = std::path::PathBuf::from(parsed_default["outputDir"].as_str().unwrap());
    assert_eq!(
        default_dir,
        std::env::temp_dir().join("agy-floating-hud-headless")
    );
    assert!(default_dir.join("collapsed_island.png").is_file());
}

#[cfg(target_os = "linux")]
#[test]
fn cli_run_without_display_exits_cleanly_with_diagnostic() {
    let out = Command::new(bin_path())
        .arg("run")
        .env_remove("DISPLAY")
        .output()
        .expect("run without DISPLAY");
    assert!(out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("DISPLAY"),
        "expected DISPLAY diagnostic on stderr, got: {stderr}"
    );
}
