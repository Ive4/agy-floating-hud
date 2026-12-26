use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;

use chrono::{SecondsFormat, Utc};
use serde_json::{json, Map, Value};

use crate::checklist::parse_task_checklist_uncached;
use crate::paths::{atomic_write_bytes, HudPaths};

pub const MAX_STDIN_BYTES: usize = 1024 * 1024;
pub const MAX_TRACKED_SESSIONS: usize = 24;

/// Extracts the core user request from raw Antigravity hook input, stripping
/// `<USER_REQUEST>` wrapper tags and `<ADDITIONAL_METADATA>` trailers.
pub fn clean_user_input(raw: &str) -> String {
    let mut text = raw.trim();
    if text.is_empty() {
        return String::new();
    }

    let lower = text.to_ascii_lowercase();
    if let Some(start_idx) = lower.find("<user_request>") {
        let after_open = start_idx + "<user_request>".len();
        if let Some(rel_end) = lower[after_open..].find("</user_request>") {
            text = &text[after_open..after_open + rel_end];
        }
    }

    let lower2 = text.to_ascii_lowercase();
    if let Some(meta_idx) = lower2.find("<additional_metadata>") {
        text = &text[..meta_idx];
    }

    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.chars().take(180).collect()
}

fn value_to_trimmed_string(val: Option<&Value>) -> String {
    match val {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.trim().to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Number(n)) => n.to_string(),
        Some(other) => other.to_string(),
    }
}

fn unquote_arg(val: Option<&Value>) -> String {
    let s = value_to_trimmed_string(val);
    if s.len() >= 2 && s.starts_with('"') && s.ends_with('"') {
        if let Ok(Value::String(parsed)) = serde_json::from_str::<Value>(&s) {
            return parsed.trim().to_string();
        }
        return s[1..s.len() - 1].trim().to_string();
    }
    s
}

/// Cross-platform basename extraction handling both Unix `/` and Windows `\` separators.
pub fn path_basename(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches(['/', '\\']);
    if trimmed.is_empty() {
        return String::new();
    }
    trimmed
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(trimmed)
        .to_string()
}

/// Produces `(tool_name, human_summary)` matching `hooks/hud_tracker.py:summarize_tool`.
pub fn summarize_tool(tool_call: Option<&Value>) -> (String, String) {
    let Some(Value::Object(obj)) = tool_call else {
        return (String::new(), String::new());
    };
    let name = value_to_trimmed_string(obj.get("name"));
    let empty_args = Map::new();
    let args = match obj.get("args") {
        Some(Value::Object(map)) => map,
        _ => &empty_args,
    };

    let summary = unquote_arg(args.get("toolSummary"));
    let path_val = {
        let p = unquote_arg(args.get("Path"));
        if !p.is_empty() {
            p
        } else {
            let tf = unquote_arg(args.get("TargetFile"));
            if !tf.is_empty() {
                tf
            } else {
                unquote_arg(args.get("ScriptPath"))
            }
        }
    };
    let base_path = path_basename(&path_val);

    if name == "ask_question" {
        return (name, "等待用户确认选项".to_string());
    }
    if !summary.is_empty() {
        return (name, summary.chars().take(90).collect());
    }
    match name.as_str() {
        "run_command" => {
            let cmd = unquote_arg(args.get("CommandLine"));
            let desc = if !cmd.is_empty() {
                format!("终端: {}", cmd.chars().take(60).collect::<String>())
            } else {
                "执行终端命令".to_string()
            };
            (name, desc)
        }
        "edit_file" | "write_file" | "replace_file_content" | "multi_replace_file_content" => {
            let desc = if !base_path.is_empty() {
                format!("编辑 {base_path}")
            } else {
                "写入文件".to_string()
            };
            (name, desc)
        }
        "read_file" | "view_file" => {
            let desc = if !base_path.is_empty() {
                format!("读取 {base_path}")
            } else {
                "读取文件".to_string()
            };
            (name, desc)
        }
        "invoke_subagent" => {
            let role = {
                let r = unquote_arg(args.get("Role"));
                if !r.is_empty() {
                    r
                } else {
                    unquote_arg(args.get("TypeName"))
                }
            };
            let desc = if !role.is_empty() {
                format!("子代理: {}", role.chars().take(50).collect::<String>())
            } else {
                "启动子代理".to_string()
            };
            (name, desc)
        }
        "search_web" => {
            let q = unquote_arg(args.get("query"));
            let desc = if !q.is_empty() {
                format!("搜索: {}", q.chars().take(50).collect::<String>())
            } else {
                "网页搜索".to_string()
            };
            (name, desc)
        }
        "" => (String::new(), String::new()),
        _ => {
            let desc = format!("完成 {name}");
            (name, desc)
        }
    }
}

pub fn derive_workspace_name(workspace_paths: Option<&Value>, cwd: &str) -> String {
    if let Some(Value::Array(arr)) = workspace_paths {
        for item in arr {
            let s = value_to_trimmed_string(Some(item));
            let clean = s.trim_end_matches(['/', '\\']);
            if !clean.is_empty() {
                let base = path_basename(clean);
                return if base.is_empty() {
                    clean.to_string()
                } else {
                    base
                };
            }
        }
    }
    let clean_cwd = cwd.trim().trim_end_matches(['/', '\\']);
    if !clean_cwd.is_empty() {
        let base = path_basename(clean_cwd);
        return if base.is_empty() {
            clean_cwd.to_string()
        } else {
            base
        };
    }
    String::new()
}

pub fn compute_phase_and_detail(
    event_name: &str,
    termination_reason: &str,
    tool_name: &str,
    tool_summary: &str,
    tool_error: &str,
) -> (&'static str, String) {
    match event_name {
        "SessionStart" => ("thinking", "新会话已启动 · 准备就绪".to_string()),
        "PreInvocation" => ("thinking", "模型正在思考与规划…".to_string()),
        "PostToolUse" => {
            if !tool_error.is_empty() {
                (
                    "thinking",
                    format!("工具返回异常 ({tool_name}) · 继续分析…"),
                )
            } else if !tool_summary.is_empty() {
                ("thinking", format!("已完成: {tool_summary}"))
            } else {
                ("thinking", "工具执行完毕 · 模型继续推理…".to_string())
            }
        }
        "PostInvocation" => ("thinking", "本轮工具链完成 · 整理回复…".to_string()),
        "Stop" => {
            let reason = termination_reason.to_ascii_uppercase();
            match reason.as_str() {
                "" | "NO_TOOL_CALL" | "TERMINAL_STEP_TYPE" | "INJECTED_RESPONSE" => {
                    ("completed", "已完成本轮回复".to_string())
                }
                "USER_CANCELED" => ("canceled", "用户已中止执行".to_string()),
                _ => ("error", format!("异常中止 ({termination_reason})")),
            }
        }
        _ => ("thinking", "处理中…".to_string()),
    }
}

/// Returns `true` if the tail of `transcript_full.jsonl` is an automatic daemon-restart
/// recovery turn (`stopped due to server restart`) after a turn that had already finished.
pub fn is_unsolicited_server_restart_turn(transcript_path: &str) -> bool {
    if transcript_path.trim().is_empty() {
        return false;
    }
    let mut path = Path::new(transcript_path).to_path_buf();
    if path.file_name().and_then(|n| n.to_str()) == Some("transcript.jsonl") {
        let full_cand = path.with_file_name("transcript_full.jsonl");
        if full_cand.is_file() {
            path = full_cand;
        }
    }
    if !path.is_file() {
        return false;
    }

    let Ok(mut fh) = File::open(&path) else {
        return false;
    };
    let Ok(meta) = fh.metadata() else {
        return false;
    };
    let size = meta.len();

    let mut raw_bytes = Vec::new();
    let skip_first_line = size > 65_536;
    if skip_first_line && fh.seek(SeekFrom::Start(size - 65_536)).is_err() {
        return false;
    }
    if fh.read_to_end(&mut raw_bytes).is_err() {
        return false;
    }

    let raw_text = String::from_utf8_lossy(&raw_bytes);
    let mut lines_iter = raw_text.lines();
    if skip_first_line {
        let _ = lines_iter.next();
    }

    let mut turn_finished = false;
    let mut in_restart_housekeeping = false;

    for line in lines_iter {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(Value::Object(entry)) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };

        let etype = value_to_trimmed_string(entry.get("type"));
        if etype == "USER_INPUT" {
            turn_finished = false;
            in_restart_housekeeping = false;
            continue;
        }

        if etype == "SYSTEM_MESSAGE" {
            let content = value_to_trimmed_string(entry.get("content"));
            if content.contains("stopped due to server restart") {
                if turn_finished {
                    in_restart_housekeeping = true;
                }
            } else if !content.contains("priority=MESSAGE_PRIORITY_LOW")
                && !content.contains("[BROWSER_HOST_FACTS")
                && !content.contains("[WEBVIEW_BROWSER_HUD]")
                && !content.contains("<latest_browser_step_result")
                && (turn_finished || in_restart_housekeeping)
            {
                in_restart_housekeeping = false;
                turn_finished = false;
            }
            continue;
        }

        let tool_calls = entry.get("tool_calls").and_then(Value::as_array);
        let has_tools = tool_calls.is_some_and(|arr| !arr.is_empty());
        let calls_ask = tool_calls.is_some_and(|arr| {
            arr.iter().any(|tc| {
                tc.as_object()
                    .and_then(|o| o.get("name"))
                    .and_then(Value::as_str)
                    == Some("ask_question")
            })
        });

        if in_restart_housekeeping {
            if calls_ask {
                in_restart_housekeeping = false;
            } else {
                continue;
            }
        }

        if etype == "PLANNER_RESPONSE" {
            turn_finished = !has_tools;
        } else {
            turn_finished = etype == "ERROR";
        }
    }

    in_restart_housekeeping
}

fn load_existing_state(state_path: &Path) -> Map<String, Value> {
    if let Ok(bytes) = fs::read(state_path) {
        if let Ok(Value::Object(map)) = serde_json::from_slice::<Value>(&bytes) {
            return map;
        }
    }
    let mut map = Map::new();
    map.insert("sessions".to_string(), Value::Object(Map::new()));
    map
}

fn non_empty_str<'a>(primary: &'a str, fallback: &'a str) -> String {
    if !primary.is_empty() {
        primary.to_string()
    } else {
        fallback.to_string()
    }
}

/// Processes a single Antigravity lifecycle hook payload and atomically updates `hud_state.json`.
/// Returns the parsed `hookEventName`.
pub fn process_hook_payload(payload: &Value, data_dir: &Path, brain_dir: &Path) -> String {
    let Some(obj) = payload.as_object() else {
        return String::new();
    };
    let event_name = value_to_trimmed_string(obj.get("hookEventName"));
    let conv_id = value_to_trimmed_string(obj.get("conversationId"));
    if conv_id.is_empty() {
        return event_name;
    }

    let state_path = data_dir.join("hud_state.json");
    let mut state = load_existing_state(&state_path);
    let mut sessions = match state.remove("sessions") {
        Some(Value::Object(map)) => map,
        _ => Map::new(),
    };

    let now_iso = Utc::now().to_rfc3339_opts(SecondsFormat::Micros, true);
    let prev = sessions
        .get(&conv_id)
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let has_prev = !prev.is_empty();

    let workspace_paths = match obj.get("workspacePaths") {
        Some(Value::Array(arr)) if !arr.is_empty() => Value::Array(arr.clone()),
        _ => match prev.get("workspacePaths") {
            Some(Value::Array(arr)) => Value::Array(arr.clone()),
            _ => Value::Array(Vec::new()),
        },
    };
    let cwd = non_empty_str(
        &value_to_trimmed_string(obj.get("cwd")),
        &value_to_trimmed_string(prev.get("cwd")),
    );
    let derived_ws = derive_workspace_name(Some(&workspace_paths), &cwd);
    let workspace_name = non_empty_str(
        &derived_ws,
        &value_to_trimmed_string(prev.get("workspaceName")),
    );

    let prev_input = value_to_trimmed_string(prev.get("lastUserInput"));
    let cleaned_input = clean_user_input(&value_to_trimmed_string(obj.get("lastUserInput")));
    let user_input = non_empty_str(&cleaned_input, &prev_input);

    let artifact_dir = non_empty_str(
        &value_to_trimmed_string(obj.get("artifactDirectoryPath")),
        &value_to_trimmed_string(prev.get("artifactDirectoryPath")),
    );
    let transcript_path = non_empty_str(
        &value_to_trimmed_string(obj.get("transcriptPath")),
        &value_to_trimmed_string(prev.get("transcriptPath")),
    );

    let prev_phase = value_to_trimmed_string(prev.get("phase"));

    // Do not let unsolicited `stopped due to server restart` auto-recovery turns overwrite
    // an already-finished session's timestamp or resurrect it as newly active.
    if has_prev
        && event_name != "SessionStart"
        && !(!user_input.is_empty() && user_input != prev_input)
        && is_unsolicited_server_restart_turn(&transcript_path)
    {
        return event_name;
    }

    let (tool_name, tool_summary) = summarize_tool(obj.get("toolCall"));
    let tool_error = if matches!(event_name.as_str(), "PostToolUse" | "Stop") {
        value_to_trimmed_string(obj.get("error"))
    } else {
        String::new()
    };
    let termination_reason = if event_name == "Stop" {
        value_to_trimmed_string(obj.get("terminationReason"))
    } else {
        String::new()
    };

    let (phase, detail) = compute_phase_and_detail(
        &event_name,
        &termination_reason,
        &tool_name,
        &tool_summary,
        &tool_error,
    );

    let mut turn_started_at = value_to_trimmed_string(prev.get("turnStartedAt"));
    if turn_started_at.is_empty()
        || event_name == "SessionStart"
        || (event_name == "PreInvocation"
            && matches!(
                prev_phase.as_str(),
                "completed" | "canceled" | "error" | "idle" | ""
            ))
        || (!user_input.is_empty() && user_input != prev_input)
    {
        turn_started_at = now_iso.clone();
    }

    let step_idx = obj
        .get("stepIdx")
        .and_then(Value::as_i64)
        .or_else(|| prev.get("stepIdx").and_then(Value::as_i64))
        .unwrap_or(0);

    let invocation_num = obj
        .get("invocationNum")
        .cloned()
        .or_else(|| prev.get("invocationNum").cloned())
        .unwrap_or_else(|| json!(0));
    let execution_num = obj
        .get("executionNum")
        .cloned()
        .or_else(|| prev.get("executionNum").cloned())
        .unwrap_or_else(|| json!(0));

    let art_path_opt = if artifact_dir.is_empty() {
        None
    } else {
        Some(Path::new(artifact_dir.as_str()))
    };
    let task_stats_val = match parse_task_checklist_uncached(art_path_opt, brain_dir, &conv_id, 90)
    {
        Some(stats) => serde_json::to_value(stats).unwrap_or(Value::Null),
        None => prev.get("taskStats").cloned().unwrap_or(Value::Null),
    };

    let fully_idle = if event_name == "Stop" {
        obj.get("fullyIdle")
            .and_then(Value::as_bool)
            .unwrap_or(true)
    } else {
        false
    };

    let completed_at = if matches!(phase, "completed" | "canceled" | "error") {
        now_iso.clone()
    } else {
        value_to_trimmed_string(prev.get("completedAt"))
    };

    let model_name = non_empty_str(
        &value_to_trimmed_string(obj.get("modelName")),
        &value_to_trimmed_string(prev.get("modelName")),
    );
    let last_event = non_empty_str(&event_name, &value_to_trimmed_string(prev.get("lastEvent")));
    let last_tool_name = non_empty_str(
        &tool_name,
        &value_to_trimmed_string(prev.get("lastToolName")),
    );
    let last_tool_summary = non_empty_str(
        &tool_summary,
        &value_to_trimmed_string(prev.get("lastToolSummary")),
    );

    let entry = json!({
        "conversationId": conv_id,
        "workspaceName": workspace_name,
        "workspacePaths": workspace_paths,
        "cwd": cwd,
        "modelName": model_name,
        "transcriptPath": transcript_path,
        "artifactDirectoryPath": artifact_dir,
        "lastUserInput": user_input,
        "lastEvent": last_event,
        "phase": phase,
        "detail": detail,
        "stepIdx": step_idx,
        "invocationNum": invocation_num,
        "executionNum": execution_num,
        "lastToolName": last_tool_name,
        "lastToolSummary": last_tool_summary,
        "lastToolError": tool_error,
        "terminationReason": termination_reason,
        "fullyIdle": fully_idle,
        "taskStats": task_stats_val,
        "turnStartedAt": turn_started_at,
        "completedAt": completed_at,
        "updatedAt": now_iso,
    });
    sessions.insert(conv_id.clone(), entry);

    if sessions.len() > MAX_TRACKED_SESSIONS {
        let mut ordered: Vec<(String, Value)> = sessions.into_iter().collect();
        ordered.sort_by(|a, b| {
            let ua = a.1.get("updatedAt").and_then(Value::as_str).unwrap_or("");
            let ub = b.1.get("updatedAt").and_then(Value::as_str).unwrap_or("");
            ub.cmp(ua)
        });
        ordered.truncate(MAX_TRACKED_SESSIONS);
        sessions = ordered.into_iter().collect();
    }

    let next_state = json!({
        "activeConversationId": conv_id,
        "updatedAt": now_iso,
        "sessions": Value::Object(sessions),
    });

    if let Ok(bytes) = serde_json::to_vec_pretty(&next_state) {
        let _ = atomic_write_bytes(&state_path, &bytes);
    }

    event_name
}

/// Fail-open hook runner reading up to 1 MiB from `reader` and always returning exit code `0`
/// with `{"decision":"allow"}` for `Stop` and `{}` for all other events (or on any error).
pub fn run_hook_io<R: Read, W: Write>(reader: R, writer: &mut W, paths: &HudPaths) -> i32 {
    let mut raw = Vec::new();
    let mut limited = reader.take(MAX_STDIN_BYTES as u64);
    let mut event_name = String::new();

    if limited.read_to_end(&mut raw).is_ok() {
        let trimmed = String::from_utf8_lossy(&raw);
        if !trimmed.trim().is_empty() {
            if let Ok(payload) = serde_json::from_str::<Value>(&trimmed) {
                if payload.is_object() {
                    event_name =
                        process_hook_payload(&payload, &paths.plugin_data_dir, &paths.brain_dir);
                }
            }
        }
    }

    let output = if event_name == "Stop" {
        r#"{"decision":"allow"}"#
    } else {
        "{}"
    };
    let _ = writer.write_all(output.as_bytes());
    let _ = writer.flush();
    0
}

/// Standard stdin/stdout entrypoint for `agy-floating-hud hook`.
pub fn run_hook_cli() -> i32 {
    let paths = HudPaths::resolve();
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut handle = stdout.lock();
    run_hook_io(stdin.lock(), &mut handle, &paths)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use tempfile::TempDir;

    #[test]
    fn test_lifecycle_and_task_checklist_progress() {
        let tmp = TempDir::new().unwrap();
        let data_dir = tmp.path().join("plugin_data");
        let brain_dir = tmp.path().join("brain");
        let art_dir = brain_dir.join("conv-1234");
        fs::create_dir_all(&art_dir).unwrap();

        fs::write(
            art_dir.join("task.md"),
            "# Tasks\n\
             - [x] Create plugin manifest\n\
             - [x] Implement lifecycle hooks\n\
             - [/] Compile Swift NSPanel HUD\n\
             - [ ] Verify installation\n",
        )
        .unwrap();

        // 1. PreInvocation starts turn
        process_hook_payload(
            &json!({
                "hookEventName": "PreInvocation",
                "conversationId": "conv-1234",
                "workspacePaths": ["/workspace/agy-floating-hud"],
                "artifactDirectoryPath": art_dir.to_string_lossy(),
                "modelName": "agy/gemini-4-carbon:high",
                "lastUserInput": "<USER_REQUEST>\n做一个桌面悬浮窗插件\n</USER_REQUEST>\n<ADDITIONAL_METADATA>now</ADDITIONAL_METADATA>"
            }),
            &data_dir,
            &brain_dir,
        );

        let state: Value =
            serde_json::from_slice(&fs::read(data_dir.join("hud_state.json")).unwrap()).unwrap();
        let s1 = &state["sessions"]["conv-1234"];
        assert_eq!(s1["workspaceName"], "agy-floating-hud");
        assert_eq!(s1["phase"], "thinking");
        assert_eq!(s1["lastUserInput"], "做一个桌面悬浮窗插件");
        assert_eq!(s1["taskStats"]["done"], 2);
        assert_eq!(s1["taskStats"]["total"], 4);
        assert_eq!(s1["taskStats"]["percent"], 50);
        assert_eq!(s1["taskStats"]["currentItem"], "Compile Swift NSPanel HUD");
        let started_at = s1["turnStartedAt"].as_str().unwrap().to_string();
        assert!(!started_at.is_empty());

        // 2. PostToolUse preserves turnStartedAt and records tool summary
        process_hook_payload(
            &json!({
                "hookEventName": "PostToolUse",
                "conversationId": "conv-1234",
                "stepIdx": 6,
                "toolCall": {
                    "name": "run_command",
                    "args": { "toolSummary": "\"Compile macOS HUD\"" }
                }
            }),
            &data_dir,
            &brain_dir,
        );
        let state2: Value =
            serde_json::from_slice(&fs::read(data_dir.join("hud_state.json")).unwrap()).unwrap();
        let s2 = &state2["sessions"]["conv-1234"];
        assert_eq!(s2["turnStartedAt"], started_at);
        assert_eq!(s2["lastToolSummary"], "Compile macOS HUD");
        assert!(s2["detail"].as_str().unwrap().contains("Compile macOS HUD"));

        // 3. Stop marks completed when terminationReason == NO_TOOL_CALL
        process_hook_payload(
            &json!({
                "hookEventName": "Stop",
                "conversationId": "conv-1234",
                "terminationReason": "NO_TOOL_CALL",
                "fullyIdle": true
            }),
            &data_dir,
            &brain_dir,
        );
        let state3: Value =
            serde_json::from_slice(&fs::read(data_dir.join("hud_state.json")).unwrap()).unwrap();
        let s3 = &state3["sessions"]["conv-1234"];
        assert_eq!(s3["phase"], "completed");
        assert!(!s3["completedAt"].as_str().unwrap().is_empty());
    }

    #[test]
    fn test_stop_error_and_cancel_states() {
        let tmp = TempDir::new().unwrap();
        let data_dir = tmp.path().join("data");
        let brain_dir = tmp.path().join("brain");

        process_hook_payload(
            &json!({
                "hookEventName": "Stop",
                "conversationId": "conv-err",
                "terminationReason": "ERROR"
            }),
            &data_dir,
            &brain_dir,
        );
        process_hook_payload(
            &json!({
                "hookEventName": "Stop",
                "conversationId": "conv-cancel",
                "terminationReason": "USER_CANCELED"
            }),
            &data_dir,
            &brain_dir,
        );
        let state: Value =
            serde_json::from_slice(&fs::read(data_dir.join("hud_state.json")).unwrap()).unwrap();
        assert_eq!(state["sessions"]["conv-err"]["phase"], "error");
        assert_eq!(state["sessions"]["conv-cancel"]["phase"], "canceled");
    }

    #[test]
    fn test_ignores_unsolicited_server_restart_housekeeping_after_completed_turn() {
        let tmp = TempDir::new().unwrap();
        let data_dir = tmp.path().join("data");
        let brain_dir = tmp.path().join("brain");
        let logs_dir = brain_dir
            .join("conv-yesterday")
            .join(".system_generated")
            .join("logs");
        fs::create_dir_all(&logs_dir).unwrap();
        let transcript_full = logs_dir.join("transcript_full.jsonl");

        // Yesterday's completed turn
        let initial_lines = format!(
            "{}\n{}\n",
            json!({
                "step_index": 10,
                "type": "USER_INPUT",
                "created_at": "2026-12-01T06:59:59Z",
                "content": "<USER_REQUEST>\n检查收录\n</USER_REQUEST>"
            }),
            json!({
                "step_index": 11,
                "type": "PLANNER_RESPONSE",
                "created_at": "2026-12-01T07:02:17Z",
                "content": "已完成检查"
            })
        );
        fs::write(&transcript_full, &initial_lines).unwrap();

        process_hook_payload(
            &json!({
                "hookEventName": "Stop",
                "conversationId": "conv-yesterday",
                "transcriptPath": transcript_full.to_string_lossy(),
                "lastUserInput": "<USER_REQUEST>\n检查收录\n</USER_REQUEST>",
                "terminationReason": "NO_TOOL_CALL"
            }),
            &data_dir,
            &brain_dir,
        );

        // Force yesterday's timestamps in hud_state.json
        let state_file = data_dir.join("hud_state.json");
        let mut saved: Value = serde_json::from_slice(&fs::read(&state_file).unwrap()).unwrap();
        saved["sessions"]["conv-yesterday"]["turnStartedAt"] = json!("2026-12-01T06:59:59+00:00");
        saved["sessions"]["conv-yesterday"]["completedAt"] = json!("2026-12-01T07:02:17+00:00");
        saved["sessions"]["conv-yesterday"]["updatedAt"] = json!("2026-12-01T07:02:17+00:00");
        fs::write(&state_file, serde_json::to_vec(&saved).unwrap()).unwrap();

        // Today: server-restart notice + auto-recovery steps
        let mut appended = initial_lines;
        appended.push_str(&format!(
            "{}\n{}\n{}\n",
            json!({
                "step_index": 12,
                "type": "SYSTEM_MESSAGE",
                "created_at": "2026-12-02T08:18:58Z",
                "content": "[Notice] All your background tasks have been stopped due to server restart."
            }),
            json!({
                "step_index": 13,
                "type": "PLANNER_RESPONSE",
                "created_at": "2026-12-02T08:19:45Z",
                "tool_calls": [{"name": "run_command", "args": {"IsDaemon": true}}]
            }),
            json!({
                "step_index": 14,
                "type": "PLANNER_RESPONSE",
                "created_at": "2026-12-02T08:20:53Z",
                "content": "服务重启自检完成"
            })
        ));
        fs::write(&transcript_full, &appended).unwrap();

        // Also test compact transcript.jsonl sibling resolution
        let compact_path = logs_dir.join("transcript.jsonl");
        fs::write(&compact_path, "").unwrap();
        assert!(is_unsolicited_server_restart_turn(
            &compact_path.to_string_lossy()
        ));

        process_hook_payload(
            &json!({
                "hookEventName": "PreInvocation",
                "conversationId": "conv-yesterday",
                "transcriptPath": transcript_full.to_string_lossy(),
                "lastUserInput": "<USER_REQUEST>\n检查收录\n</USER_REQUEST>"
            }),
            &data_dir,
            &brain_dir,
        );
        process_hook_payload(
            &json!({
                "hookEventName": "Stop",
                "conversationId": "conv-yesterday",
                "transcriptPath": transcript_full.to_string_lossy(),
                "lastUserInput": "<USER_REQUEST>\n检查收录\n</USER_REQUEST>",
                "terminationReason": "NO_TOOL_CALL"
            }),
            &data_dir,
            &brain_dir,
        );

        let after_restart: Value = serde_json::from_slice(&fs::read(&state_file).unwrap()).unwrap();
        let entry = &after_restart["sessions"]["conv-yesterday"];
        assert_eq!(entry["completedAt"], "2026-12-01T07:02:17+00:00");
        assert_eq!(entry["updatedAt"], "2026-12-01T07:02:17+00:00");
        assert_eq!(entry["phase"], "completed");

        // A genuine new user prompt later DOES update the session normally
        appended.push_str(&format!(
            "{}\n",
            json!({
                "step_index": 15,
                "type": "USER_INPUT",
                "created_at": "2026-12-02T09:00:00Z",
                "content": "<USER_REQUEST>\n今天再查一次\n</USER_REQUEST>"
            })
        ));
        fs::write(&transcript_full, &appended).unwrap();

        process_hook_payload(
            &json!({
                "hookEventName": "PreInvocation",
                "conversationId": "conv-yesterday",
                "transcriptPath": transcript_full.to_string_lossy(),
                "lastUserInput": "<USER_REQUEST>\n今天再查一次\n</USER_REQUEST>"
            }),
            &data_dir,
            &brain_dir,
        );
        let resumed_all: Value = serde_json::from_slice(&fs::read(&state_file).unwrap()).unwrap();
        let resumed = &resumed_all["sessions"]["conv-yesterday"];
        assert_eq!(resumed["phase"], "thinking");
        assert_ne!(resumed["updatedAt"], "2026-12-01T07:02:17+00:00");
    }

    #[test]
    fn test_max_tracked_sessions_cap_and_tool_summarization() {
        let tmp = TempDir::new().unwrap();
        let data_dir = tmp.path().join("data");
        let brain_dir = tmp.path().join("brain");

        for i in 0..30 {
            process_hook_payload(
                &json!({
                    "hookEventName": "PreInvocation",
                    "conversationId": format!("conv-{i:02}"),
                }),
                &data_dir,
                &brain_dir,
            );
        }
        let state: Value =
            serde_json::from_slice(&fs::read(data_dir.join("hud_state.json")).unwrap()).unwrap();
        assert_eq!(
            state["sessions"].as_object().unwrap().len(),
            MAX_TRACKED_SESSIONS
        );

        assert_eq!(
            summarize_tool(Some(&json!({
                "name": "edit_file",
                "args": { "TargetFile": "C:\\Users\\dev\\repo\\src\\main.rs" }
            }))),
            ("edit_file".to_string(), "编辑 main.rs".to_string())
        );
        assert_eq!(
            summarize_tool(Some(&json!({ "name": "ask_question", "args": {} }))),
            ("ask_question".to_string(), "等待用户确认选项".to_string())
        );
        assert_eq!(
            summarize_tool(Some(&json!({
                "name": "invoke_subagent",
                "args": { "Role": "verifier" }
            }))),
            (
                "invoke_subagent".to_string(),
                "子代理: verifier".to_string()
            )
        );
    }

    #[test]
    fn test_run_hook_io_fail_open_and_stop_allow() {
        let tmp = TempDir::new().unwrap();
        let paths = HudPaths::from_dirs(tmp.path().join("app"), tmp.path().join("plugin"));

        // Stop -> {"decision":"allow"}
        let mut out_stop = Vec::new();
        let code = run_hook_io(
            Cursor::new(
                r#"{"hookEventName":"Stop","conversationId":"c1","terminationReason":"NO_TOOL_CALL"}"#,
            ),
            &mut out_stop,
            &paths,
        );
        assert_eq!(code, 0);
        assert_eq!(
            String::from_utf8(out_stop).unwrap(),
            r#"{"decision":"allow"}"#
        );

        // PreInvocation -> {}
        let mut out_pre = Vec::new();
        let code2 = run_hook_io(
            Cursor::new(r#"{"hookEventName":"PreInvocation","conversationId":"c1"}"#),
            &mut out_pre,
            &paths,
        );
        assert_eq!(code2, 0);
        assert_eq!(String::from_utf8(out_pre).unwrap(), "{}");

        // Malformed JSON -> fail-open exit 0 and {}
        let mut out_bad = Vec::new();
        let code3 = run_hook_io(Cursor::new(b"{not-valid-json"), &mut out_bad, &paths);
        assert_eq!(code3, 0);
        assert_eq!(String::from_utf8(out_bad).unwrap(), "{}");

        // Oversized (>1 MiB) input -> truncated & fail-open exit 0 and {}
        let huge = vec![b' '; MAX_STDIN_BYTES + 4096];
        let mut out_huge = Vec::new();
        let code4 = run_hook_io(Cursor::new(huge), &mut out_huge, &paths);
        assert_eq!(code4, 0);
        assert_eq!(String::from_utf8(out_huge).unwrap(), "{}");
    }
}
