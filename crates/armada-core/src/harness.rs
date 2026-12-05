//! Harness adapters (`claude`, `codex`, `agy`, `pi`, `command`), two-stage
//! verified resume, session import, deterministic allow rules, honest cross-CLI
//! verbs, and rich typed state classification.

use std::fs;
use std::path::{Path, PathBuf};

use olo_armada_proto::{AgentManifest, AgentState, AllowRule, ApprovalBox, ApprovalChoice, CliKind, Effort, QuestionBox, SessionLineage, UsageStats, new_id, now_ms};
use rusqlite::Connection;

/// Snapshot of a harness conversation inspected directly from its on-disk store.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConversationProbe {
    pub found: bool,
    pub conversation_id: String,
    pub transcript_path: Option<PathBuf>,
    pub step_count: u64,
    pub mtime_ms: i64,
}

/// The shell the daemon's account signs in to (its passwd entry's), `/bin/sh` when it has none
/// or it isn't there to run.
fn login_shell() -> String {
    // SAFETY: getpwuid's record is read at once, on the thread that asked, and copied.
    let named = unsafe {
        let pw = libc::getpwuid(libc::getuid());
        if pw.is_null() || (*pw).pw_shell.is_null() { None } else { Some(std::ffi::CStr::from_ptr((*pw).pw_shell).to_string_lossy().into_owned()) }
    };
    named.filter(|shell| std::path::Path::new(shell).is_file() && !shell.ends_with("nologin") && !shell.ends_with("/false")).unwrap_or_else(|| "/bin/sh".into())
}

/// Build the launch command argv for an agent manifest.
///
/// Safety rule: NEVER passes `--continue` / "continue last" (which picks another
/// project in a shared home). Always passes explicit `--resume <conversation_id>`
/// when resuming a recorded session.
pub fn build_spawn_argv(manifest: &AgentManifest, resume_id: Option<&str>) -> Vec<String> {
    build_spawn_argv_with_fresh(manifest, resume_id, None)
}

/// Build the launch command argv for an agent manifest, optionally assigning a
/// daemon-chosen `fresh_session_id` (for Claude `--session-id`) when starting fresh.
pub fn build_spawn_argv_with_fresh(manifest: &AgentManifest, resume_id: Option<&str>, fresh_session_id: Option<&str>) -> Vec<String> {
    let mut argv = Vec::new();
    match manifest.cli {
        CliKind::Claude => {
            argv.push("claude".into());
            if manifest.policy.full_permissions {
                argv.push("--dangerously-skip-permissions".into());
            }
            if let Some(ref m) = manifest.model {
                argv.extend(["--model".into(), m.clone()]);
            }
            if let Some(eff) = manifest.effort {
                argv.extend(["--effort".into(), eff.as_str().to_owned()]);
            }
            if let Some(id) = resume_id {
                argv.extend(["--resume".into(), id.to_owned()]);
            } else if let Some(sid) = fresh_session_id {
                argv.extend(["--session-id".into(), sid.to_owned()]);
            }
            if !manifest.policy.deny_tools.is_empty() {
                argv.extend(["--disallowedTools".into(), manifest.policy.deny_tools.join(",")]);
            }
            argv.extend(manifest.flags.iter().cloned());
        }
        CliKind::Codex => {
            argv.push("codex".into());
            if let Some(id) = resume_id {
                argv.extend(["resume".into(), id.to_owned()]);
            }
            if manifest.policy.full_permissions {
                argv.push("--dangerously-bypass-approvals-and-sandbox".into());
            } else if let Some(ref sb) = manifest.policy.sandbox {
                argv.extend(["-s".into(), sb.clone()]);
            }
            if let Some(ref m) = manifest.model {
                argv.extend(["-m".into(), m.clone()]);
            }
            if let Some(eff) = manifest.effort {
                argv.extend(["-c".into(), format!("model_reasoning_effort=\"{}\"", eff.as_str())]);
            }
            argv.extend(manifest.flags.iter().cloned());
        }
        CliKind::Antigravity => {
            argv.push("agy".into());
            if manifest.policy.full_permissions {
                argv.push("--dangerously-skip-permissions".into());
            }
            if let Some(id) = resume_id {
                argv.extend(["--resume".into(), id.to_owned()]);
            }
            if let Some(ref m) = manifest.model {
                argv.extend(["--model".into(), m.clone()]);
            }
            if let Some(eff) = manifest.effort {
                argv.extend(["--effort".into(), eff.as_str().to_owned()]);
            }
            argv.extend(manifest.flags.iter().cloned());
        }
        CliKind::Pi => {
            argv.push("pi".into());
            if manifest.policy.full_permissions {
                argv.push("--approve".into());
            }
            if let Some(id) = resume_id {
                argv.extend(["--session-id".into(), id.to_owned()]);
            }
            if let Some(ref m) = manifest.model {
                argv.extend(["--model".into(), m.clone()]);
            }
            if let Some(eff) = manifest.effort {
                argv.extend(["--thinking".into(), eff.as_str().to_owned()]);
            }
            if !manifest.policy.deny_tools.is_empty() {
                argv.extend(["--exclude-tools".into(), manifest.policy.deny_tools.join(",")]);
            }
            argv.extend(manifest.flags.iter().cloned());
        }
        CliKind::Command => {
            if manifest.flags.is_empty() {
                // (No command given is a terminal: the account's own shell, as a login has it.)
                argv.extend([login_shell(), "-l".into()]);
            } else {
                argv.extend(manifest.flags.iter().cloned());
            }
        }
    }
    argv
}

/// Encode a project working folder path the way Claude Code names `~/.claude/projects/<dir>`.
pub fn claude_project_key(cwd: &str) -> String {
    cwd.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect()
}

/// Inspect a harness's real on-disk store for `conversation_id` under `home`.
pub fn probe_conversation(cli: CliKind, home: &Path, cwd: &str, conversation_id: &str) -> ConversationProbe {
    let mut probe = ConversationProbe { conversation_id: conversation_id.to_owned(), ..Default::default() };
    match cli {
        CliKind::Claude => {
            let proj = claude_project_key(cwd);
            let p = home.join(".claude/projects").join(proj).join(format!("{conversation_id}.jsonl"));
            if p.is_file() {
                probe.found = true;
                probe.mtime_ms = file_mtime_ms(&p);
                probe.step_count = count_lines(&p);
                probe.transcript_path = Some(p);
            }
        }
        CliKind::Codex => {
            let root = home.join(".codex/sessions");
            if let Some(p) = find_file_containing(&root, conversation_id, "jsonl") {
                probe.found = true;
                probe.mtime_ms = file_mtime_ms(&p);
                probe.step_count = count_lines(&p);
                probe.transcript_path = Some(p);
            }
        }
        CliKind::Antigravity => {
            let db_path = home.join(".gemini/antigravity-cli/conversations").join(format!("{conversation_id}.db"));
            let log_path = home.join(".gemini/antigravity-cli/brain").join(conversation_id).join(".system_generated/logs/transcript.jsonl");
            if db_path.is_file() {
                probe.found = true;
                probe.mtime_ms = file_mtime_ms(&db_path).max(file_mtime_ms(&log_path));
                probe.step_count = if log_path.is_file() { count_lines(&log_path) } else { sqlite_step_count(&db_path).unwrap_or(1) };
                probe.transcript_path = Some(if log_path.is_file() { log_path } else { db_path });
            } else if log_path.is_file() {
                probe.found = true;
                probe.mtime_ms = file_mtime_ms(&log_path);
                probe.step_count = count_lines(&log_path);
                probe.transcript_path = Some(log_path);
            }
        }
        CliKind::Pi => {
            // Pi stores sessions as JSONL files under `$PI_CODING_AGENT_SESSION_DIR`,
            // `$PI_CODING_AGENT_DIR/sessions`, or `~/.pi/agent/sessions`.
            let candidates = [
                std::env::var_os("PI_CODING_AGENT_SESSION_DIR").map(PathBuf::from),
                std::env::var_os("PI_CODING_AGENT_DIR").map(|d| PathBuf::from(d).join("sessions")),
                Some(home.join(".pi/agent/sessions")),
                Some(home.join(".pi/sessions")),
            ];
            for root in candidates.into_iter().flatten() {
                if let Some(p) = find_file_containing(&root, conversation_id, "jsonl") {
                    probe.found = true;
                    probe.mtime_ms = file_mtime_ms(&p);
                    probe.step_count = count_lines(&p);
                    probe.transcript_path = Some(p);
                    break;
                }
            }
        }
        CliKind::Command => {}
    }
    probe
}

/// Stage 1 of two-stage verified resume: check that the harness actually loaded the
/// recorded conversation (either screen/banner confirms it or the store file exists
/// and no newer unintended conversation replaced it).
pub fn verify_resume_stage1_loaded(cli: CliKind, home: &Path, cwd: &str, expected_id: &str, screen_text: &str) -> Result<ConversationProbe, String> {
    let probe = probe_conversation(cli, home, cwd, expected_id);
    if !probe.found && cli != CliKind::Command {
        return Err(format!("recorded conversation `{expected_id}` not found in {} store under {}", cli.as_str(), home.display()));
    }
    // Antigravity/Claude startup banners that explicitly signal a brand-new empty conversation.
    let lower = screen_text.to_ascii_lowercase();
    if lower.contains("conversation not found") || lower.contains("starting new conversation") {
        return Err(format!("harness failed to load `{expected_id}` and opened a new conversation"));
    }
    Ok(probe)
}

/// Stage 2 of two-stage verified resume: prove after the first prompt/turn that
/// (a) the live session still holds `expected_id`, AND (b) its step count strictly grew.
#[allow(clippy::result_large_err)]
pub fn verify_resume_stage2_progressed(cli: CliKind, home: &Path, cwd: &str, expected_id: &str, before_steps: u64, observed_live_id: Option<&str>) -> Result<ConversationProbe, AgentState> {
    if let Some(live) = observed_live_id
        && live != expected_id
    {
        return Err(AgentState::ResumeMismatch { expected: expected_id.to_owned(), actual: live.to_owned() });
    }
    let after = probe_conversation(cli, home, cwd, expected_id);
    if !after.found {
        return Err(AgentState::ResumeMismatch { expected: expected_id.to_owned(), actual: "missing_after_turn".into() });
    }
    if after.step_count <= before_steps {
        return Err(AgentState::ResumeMismatch { expected: format!("{expected_id} (steps > {before_steps})"), actual: format!("unchanged step count ({})", after.step_count) });
    }
    Ok(after)
}

/// Backup a harness conversation's on-disk files into `backup_dir` before resuming.
pub fn backup_conversation(cli: CliKind, home: &Path, cwd: &str, conversation_id: &str, backup_dir: &Path) -> std::io::Result<Option<PathBuf>> {
    let probe = probe_conversation(cli, home, cwd, conversation_id);
    let Some(src) = probe.transcript_path else { return Ok(None) };
    fs::create_dir_all(backup_dir)?;
    let dst = backup_dir.join(format!("{}-{}-{}.bak", cli.as_str(), conversation_id, now_ms()));
    fs::copy(&src, &dst)?;
    Ok(Some(dst))
}

/// Migrate a conversation from `source_home` (e.g. `/home/sam`) into `target_home`
/// (e.g. `/home/olo-agent-armada`), rewriting home/project paths cleanly so
/// two-stage verified resume succeeds in the new home.
pub fn import_session(cli: CliKind, source_home: &Path, target_home: &Path, conversation_id: &str, source_cwd: &str, target_cwd: &str) -> Result<SessionLineage, String> {
    let src_home_s = source_home.to_string_lossy().to_string();
    let dst_home_s = target_home.to_string_lossy().to_string();

    match cli {
        CliKind::Claude => {
            let src_file = source_home.join(".claude/projects").join(claude_project_key(source_cwd)).join(format!("{conversation_id}.jsonl"));
            if !src_file.is_file() {
                return Err(format!("source Claude transcript not found: {}", src_file.display()));
            }
            let dst_dir = target_home.join(".claude/projects").join(claude_project_key(target_cwd));
            fs::create_dir_all(&dst_dir).map_err(|e| e.to_string())?;
            let dst_file = dst_dir.join(format!("{conversation_id}.jsonl"));
            let raw = fs::read_to_string(&src_file).map_err(|e| e.to_string())?;
            let rewritten = raw.replace(source_cwd, target_cwd).replace(&src_home_s, &dst_home_s);
            fs::write(&dst_file, rewritten).map_err(|e| e.to_string())?;
            let steps = count_lines(&dst_file);
            Ok(SessionLineage {
                conversation_id: Some(conversation_id.to_owned()),
                cli_session_id: Some(conversation_id.to_owned()),
                transcript_path: Some(dst_file.to_string_lossy().to_string()),
                step_count: steps,
                resume_verified: false,
                ..Default::default()
            })
        }
        CliKind::Codex => {
            let src_file = find_file_containing(&source_home.join(".codex/sessions"), conversation_id, "jsonl")
                .ok_or_else(|| format!("source Codex session `{conversation_id}` not found under {}", source_home.display()))?;
            let rel = src_file.strip_prefix(source_home.join(".codex/sessions")).map_err(|e| e.to_string())?;
            let dst_file = target_home.join(".codex/sessions").join(rel);
            if let Some(p) = dst_file.parent() {
                fs::create_dir_all(p).map_err(|e| e.to_string())?;
            }
            let raw = fs::read_to_string(&src_file).map_err(|e| e.to_string())?;
            let rewritten = raw.replace(source_cwd, target_cwd).replace(&src_home_s, &dst_home_s);
            fs::write(&dst_file, rewritten).map_err(|e| e.to_string())?;
            let steps = count_lines(&dst_file);
            Ok(SessionLineage {
                conversation_id: Some(conversation_id.to_owned()),
                cli_session_id: Some(conversation_id.to_owned()),
                transcript_path: Some(dst_file.to_string_lossy().to_string()),
                step_count: steps,
                resume_verified: false,
                ..Default::default()
            })
        }
        CliKind::Antigravity => {
            let src_db = source_home.join(".gemini/antigravity-cli/conversations").join(format!("{conversation_id}.db"));
            if !src_db.is_file() {
                return Err(format!("source Antigravity DB not found: {}", src_db.display()));
            }
            let dst_dir = target_home.join(".gemini/antigravity-cli/conversations");
            fs::create_dir_all(&dst_dir).map_err(|e| e.to_string())?;
            let dst_db = dst_dir.join(format!("{conversation_id}.db"));
            // Copy clean SQLite backup snapshot so WAL pages are included cleanly.
            let src_conn = Connection::open(&src_db).map_err(|e| e.to_string())?;
            let mut dst_conn = Connection::open(&dst_db).map_err(|e| e.to_string())?;
            let backup = rusqlite::backup::Backup::new(&src_conn, &mut dst_conn).map_err(|e| e.to_string())?;
            backup.run_to_completion(100, std::time::Duration::from_millis(5), None).map_err(|e| e.to_string())?;
            // Also copy brain transcript log if present.
            let src_log = source_home.join(".gemini/antigravity-cli/brain").join(conversation_id).join(".system_generated/logs/transcript.jsonl");
            let mut steps = sqlite_step_count(&dst_db).unwrap_or(1);
            if src_log.is_file() {
                let dst_log = target_home.join(".gemini/antigravity-cli/brain").join(conversation_id).join(".system_generated/logs/transcript.jsonl");
                if let Some(p) = dst_log.parent() {
                    let _ = fs::create_dir_all(p);
                }
                if fs::copy(&src_log, &dst_log).is_ok() {
                    steps = count_lines(&dst_log);
                }
            }
            Ok(SessionLineage {
                conversation_id: Some(conversation_id.to_owned()),
                cli_session_id: Some(conversation_id.to_owned()),
                transcript_path: Some(dst_db.to_string_lossy().to_string()),
                step_count: steps,
                resume_verified: false,
                ..Default::default()
            })
        }
        CliKind::Pi => {
            let src_roots = [source_home.join(".pi/agent/sessions"), source_home.join(".pi/sessions")];
            let src_file = src_roots
                .iter()
                .find_map(|r| find_file_containing(r, conversation_id, "jsonl"))
                .ok_or_else(|| format!("source Pi session `{conversation_id}` not found under {}", source_home.display()))?;
            let dst_dir = target_home.join(".pi/agent/sessions");
            fs::create_dir_all(&dst_dir).map_err(|e| e.to_string())?;
            let fname = src_file.file_name().ok_or("invalid Pi session filename")?;
            let dst_file = dst_dir.join(fname);
            let raw = fs::read_to_string(&src_file).map_err(|e| e.to_string())?;
            let rewritten = raw.replace(source_cwd, target_cwd).replace(&src_home_s, &dst_home_s);
            fs::write(&dst_file, rewritten).map_err(|e| e.to_string())?;
            let steps = count_lines(&dst_file);
            Ok(SessionLineage {
                conversation_id: Some(conversation_id.to_owned()),
                cli_session_id: Some(conversation_id.to_owned()),
                transcript_path: Some(dst_file.to_string_lossy().to_string()),
                step_count: steps,
                resume_verified: false,
                ..Default::default()
            })
        }
        CliKind::Command => Err("session import not applicable to plain command".into()),
    }
}

/// Discover the newest conversation created on disk by `cli` after `since_ms`
/// so daemon-started Codex/Antigravity/Pi/Claude sessions automatically record
/// their real harness conversation ID for future verified resumes.
pub fn discover_latest_conversation(cli: CliKind, home: &Path, cwd: &str, since_ms: i64) -> Option<ConversationProbe> {
    let mut best: Option<(i64, PathBuf, String)> = None;
    let mut consider = |p: PathBuf, id: String| {
        let mtime = file_mtime_ms(&p);
        if mtime >= since_ms && best.as_ref().is_none_or(|(bm, _, _)| mtime > *bm) {
            best = Some((mtime, p, id));
        }
    };
    match cli {
        CliKind::Claude => {
            let dir = home.join(".claude/projects").join(claude_project_key(cwd));
            if let Ok(rd) = fs::read_dir(&dir) {
                for e in rd.flatten() {
                    let p = e.path();
                    if p.extension().and_then(|s| s.to_str()) == Some("jsonl")
                        && let Some(stem) = p.file_stem().and_then(|s| s.to_str())
                    {
                        consider(p.clone(), stem.to_owned());
                    }
                }
            }
        }
        CliKind::Codex => {
            let root = home.join(".codex/sessions");
            for p in collect_files_with_ext(&root, "jsonl") {
                if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
                    // Codex filenames often end in `-<uuid>.jsonl` or equal `<uuid>.jsonl`.
                    let id = extract_uuid_tail(stem).unwrap_or_else(|| stem.to_owned());
                    consider(p, id);
                }
            }
        }
        CliKind::Antigravity => {
            let dir = home.join(".gemini/antigravity-cli/conversations");
            if let Ok(rd) = fs::read_dir(&dir) {
                for e in rd.flatten() {
                    let p = e.path();
                    if p.extension().and_then(|s| s.to_str()) == Some("db")
                        && let Some(stem) = p.file_stem().and_then(|s| s.to_str())
                    {
                        consider(p.clone(), stem.to_owned());
                    }
                }
            }
        }
        CliKind::Pi => {
            let candidates = [
                std::env::var_os("PI_CODING_AGENT_SESSION_DIR").map(PathBuf::from),
                std::env::var_os("PI_CODING_AGENT_DIR").map(|d| PathBuf::from(d).join("sessions")),
                Some(home.join(".pi/agent/sessions")),
                Some(home.join(".pi/sessions")),
            ];
            for root in candidates.into_iter().flatten() {
                for p in collect_files_with_ext(&root, "jsonl") {
                    if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
                        let id = extract_uuid_tail(stem).unwrap_or_else(|| stem.to_owned());
                        consider(p, id);
                    }
                }
            }
        }
        CliKind::Command => return None,
    }
    let (mtime_ms, p, id) = best?;
    let step_count = if p.extension().and_then(|s| s.to_str()) == Some("db") { sqlite_step_count(&p).unwrap_or(1) } else { count_lines(&p) };
    Some(ConversationProbe { found: true, conversation_id: id, transcript_path: Some(p), step_count, mtime_ms })
}

/// Extracted assistant text along with whether the transcript marks the turn
/// complete (`end_turn` / no pending `tool_use` block) versus a mid-turn
/// `tool_use` progress message whose final `end_turn` line may flush moments later.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtractedMessage {
    pub text: String,
    pub is_final_turn: bool,
}

/// Extract the last assistant message from a harness JSONL transcript (bounded to 4096 chars),
/// distinguishing mid-turn `tool_use` progress text from a completed `end_turn` message so the
/// monitor can re-emit `AgentIdle` if Claude flushes the final `end_turn` text after the screen
/// already looks idle.
pub fn extract_last_assistant_message_detail(transcript_path: Option<&Path>, fallback_screen: &str) -> Option<ExtractedMessage> {
    if let Some(path) = transcript_path
        && path.is_file()
        && path.extension().and_then(|s| s.to_str()) == Some("jsonl")
        && let Ok(raw) = fs::read_to_string(path)
    {
        for line in raw.lines().rev() {
            let t = line.trim();
            if t.is_empty() {
                continue;
            }
            let Ok(v) = serde_json::from_str::<serde_json::Value>(t) else { continue };
            if let Some((text, is_final_turn)) = extract_assistant_text_from_json(&v) {
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    return Some(ExtractedMessage { text: truncate_chars(trimmed, 4096), is_final_turn });
                }
            }
        }
    }
    // Fallback: take the last non-empty, non-chrome lines from the terminal screen.
    let lines: Vec<&str> = fallback_screen
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && *l != ">" && *l != "❯" && !l.starts_with("❯ ") && !l.chars().all(|c| matches!(c, '─' | '━' | '═' | '-' | '=' | ' ')))
        .collect();
    if lines.is_empty() {
        return None;
    }
    let start = lines.len().saturating_sub(8);
    Some(ExtractedMessage { text: truncate_chars(&lines[start..].join("\n"), 2048), is_final_turn: true })
}

/// Extract the last assistant message from a harness JSONL transcript (bounded to 4096 chars),
/// falling back cleanly to recent non-chrome lines on screen when no transcript is available.
pub fn extract_last_assistant_message(transcript_path: Option<&Path>, fallback_screen: &str) -> Option<String> {
    extract_last_assistant_message_detail(transcript_path, fallback_screen).map(|m| m.text)
}

fn extract_assistant_text_from_json(v: &serde_json::Value) -> Option<(String, bool)> {
    // Claude / Pi JSONL: {"type":"assistant","message":{"role":"assistant","stop_reason":"end_turn"|"tool_use","content":[{"type":"text","text":"..."}]}}
    // or {"role":"assistant","content":"..."}
    // Codex JSONL: {"type":"response_item","payload":{"role":"assistant","content":[{"type":"output_text","text":"..."}]}}
    // Agy transcript: {"role":"assistant","text":"..."} or {"type":"model","parts":[{"text":"..."}]}
    let role = v
        .get("role")
        .and_then(|r| r.as_str())
        .or_else(|| v.get("message").and_then(|m| m.get("role")).and_then(|r| r.as_str()))
        .or_else(|| v.get("payload").and_then(|p| p.get("role")).and_then(|r| r.as_str()))
        .or_else(|| v.get("type").and_then(|t| t.as_str()));
    let is_assistant = matches!(role, Some("assistant" | "model" | "agent_message"));
    if !is_assistant {
        return None;
    }
    let stop_reason = v
        .get("stop_reason")
        .and_then(|s| s.as_str())
        .or_else(|| v.get("message").and_then(|m| m.get("stop_reason")).and_then(|s| s.as_str()))
        .or_else(|| v.get("payload").and_then(|p| p.get("stop_reason")).and_then(|s| s.as_str()));
    if let Some(s) = v.get("text").and_then(|t| t.as_str()) {
        let is_final = stop_reason != Some("tool_use");
        return Some((s.to_owned(), is_final));
    }
    let content = v.get("content").or_else(|| v.get("message").and_then(|m| m.get("content"))).or_else(|| v.get("payload").and_then(|p| p.get("content"))).or_else(|| v.get("parts"))?;
    if let Some(s) = content.as_str() {
        let is_final = stop_reason != Some("tool_use");
        return Some((s.to_owned(), is_final));
    }
    if let Some(arr) = content.as_array() {
        let mut parts = Vec::new();
        let mut has_tool_use = false;
        for item in arr {
            let kind = item.get("type").and_then(|x| x.as_str()).unwrap_or("text");
            if kind == "tool_use" {
                has_tool_use = true;
            }
            if let Some(t) = item.get("text").and_then(|x| x.as_str())
                && (kind == "text" || kind == "output_text")
            {
                parts.push(t);
            }
        }
        if !parts.is_empty() {
            let is_final = match stop_reason {
                Some("end_turn") => true,
                Some("tool_use") => false,
                _ => !has_tool_use,
            };
            return Some((parts.join("\n"), is_final));
        }
    }
    None
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_owned()
    } else {
        let mut out: String = s.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

/// Parse live context percentage from harness status lines (bottom 8 lines).
pub fn parse_context_usage(screen_text: &str, prev: &UsageStats) -> UsageStats {
    let mut next = prev.clone();
    let tail: Vec<&str> = screen_text.lines().rev().take(8).collect();
    for line in tail {
        let lower = line.to_ascii_lowercase();
        // Match "46% ctx", "46% context", "ctx: 46%", "context: 46%", "context left: 54%"
        if (lower.contains("ctx") || lower.contains("context"))
            && let Some(pct) = extract_percent(&lower)
        {
            next.context_pct = if lower.contains("left") || lower.contains("remaining") { (100.0 - pct).clamp(0.0, 100.0) } else { pct.clamp(0.0, 100.0) };
            if next.context_limit_tokens > 0 {
                next.context_used_tokens = ((next.context_pct / 100.0) * next.context_limit_tokens as f32) as u64;
            }
            break;
        }
    }
    next
}

fn extract_percent(s: &str) -> Option<f32> {
    let bytes = s.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'%' && i > 0 {
            let mut start = i;
            while start > 0 && (bytes[start - 1].is_ascii_digit() || bytes[start - 1] == b'.') {
                start -= 1;
            }
            if start < i
                && let Ok(val) = s[start..i].parse::<f32>()
                && (0.0..=100.0).contains(&val)
            {
                return Some(val);
            }
        }
    }
    None
}

/// Resolve the 1-based menu option index for a slow-response menu strictly by its on-screen label.
/// Refuses (`Err`) if the screen labels cannot be matched unambiguously — NEVER guesses a digit!
pub fn find_slow_menu_choice(options: &[String], keep_waiting: bool) -> Result<usize, String> {
    if options.is_empty() {
        return Err("slow-response menu options could not be read from screen; refusing to guess a digit".into());
    }
    let matches_target = |opt: &str| -> bool {
        let l = opt.to_ascii_lowercase();
        if keep_waiting {
            l.contains("keep waiting") || l.contains("continue waiting") || l.contains("wait") || l.contains("stay")
        } else {
            l.contains("switch") || l.contains("faster") || l.contains("change model")
        }
    };
    let hits: Vec<usize> = options.iter().enumerate().filter_map(|(i, o)| matches_target(o).then_some(i + 1)).collect();
    match hits.as_slice() {
        [idx] => Ok(*idx),
        [] => Err(format!("no slow-response option matched {} in on-screen options {:?}", if keep_waiting { "keep_waiting" } else { "switch_model" }, options)),
        _ => Err(format!("ambiguous slow-response options {options:?}; refusing to guess")),
    }
}

/// Map a named key (`enter`, `esc`, `shift-left`, `ctrl-c`, `y`, `2`, ...) to terminal bytes.
pub fn named_key_bytes(key: &str) -> Result<Vec<u8>, String> {
    let trimmed = key.trim();
    if trimmed.is_empty() {
        return Err("key name cannot be empty".into());
    }
    let bytes: Vec<u8> = match trimmed.to_ascii_lowercase().as_str() {
        "enter" | "return" | "cr" => b"\r".to_vec(),
        "esc" | "escape" => b"\x1b".to_vec(),
        "tab" => b"\t".to_vec(),
        "shift-tab" | "backtab" => b"\x1b[Z".to_vec(),
        "space" => b" ".to_vec(),
        "backspace" | "bs" => b"\x7f".to_vec(),
        "up" => b"\x1b[A".to_vec(),
        "down" => b"\x1b[B".to_vec(),
        "right" => b"\x1b[C".to_vec(),
        "left" => b"\x1b[D".to_vec(),
        "shift-up" => b"\x1b[1;2A".to_vec(),
        "shift-down" => b"\x1b[1;2B".to_vec(),
        "shift-right" => b"\x1b[1;2C".to_vec(),
        "shift-left" => b"\x1b[1;2D".to_vec(),
        "ctrl-c" => vec![0x03],
        "ctrl-d" => vec![0x04],
        "ctrl-l" => vec![0x0c],
        "ctrl-u" => vec![0x15],
        "ctrl-w" => vec![0x17],
        "ctrl-z" => vec![0x1a],
        _ if trimmed.len() == 1 && trimmed.is_ascii() => trimmed.as_bytes().to_vec(),
        _ => return Err(format!("unsupported key name `{trimmed}` (use enter, esc, tab, up/down/left/right, shift-left, ctrl-c, or single ASCII char)")),
    };
    Ok(bytes)
}

/// Classify live terminal screen text into a rich typed [`AgentState`], plus whether
/// a harness compaction status line was just observed on screen.
pub fn classify_screen(cli: CliKind, screen_text: &str, prev_state: &AgentState) -> (AgentState, bool) {
    let all_lines: Vec<&str> = screen_text.lines().collect();
    let tail_start = all_lines.len().saturating_sub(10);
    let tail_lines = &all_lines[tail_start..];

    // Compaction detection strictly scoped to harness status lines (never matches prose!).
    let compacted = tail_lines.iter().any(|l| {
        let t = l.trim().trim_start_matches(['✻', '✓', '•', 'ℹ', '⚡', ' ']).to_ascii_lowercase();
        t.starts_with("conversation compacted") || t.starts_with("context compacted") || t.starts_with("auto-compacted") || t.starts_with("compacted conversation") || t.starts_with("[compacted")
    });

    // Error states strictly scoped to harness error/status lines (bottom 10 lines or explicit error prefixes)
    // so builder output or log greps 25 rows up NEVER trip false Quota/Capacity/Auth states!
    let error_surface: String = all_lines
        .iter()
        .enumerate()
        .filter(|(idx, l)| {
            if *idx >= tail_start {
                return true;
            }
            let t = l.trim().to_ascii_lowercase();
            t.starts_with("error:") || t.starts_with("api error") || t.starts_with("http ") || t.starts_with("⚠") || t.starts_with("✗") || t.starts_with("✕") || t.starts_with("no capacity available")
        })
        .map(|(_, l)| *l)
        .collect::<Vec<_>>()
        .join("\n");
    let err_lower = error_surface.to_ascii_lowercase();
    let lower = screen_text.to_ascii_lowercase();

    // 1. Auth expired (NEVER auto-type login commands!).
    if err_lower.contains("oauth token has expired")
        || err_lower.contains("please run /login")
        || err_lower.contains("authentication expired")
        || err_lower.contains("session expired. please log in")
        || err_lower.contains("401 unauthorized")
    {
        return (AgentState::AuthExpired { provider: cli.provider_name().into(), account: None, detail: tail_summary(&error_surface, 3) }, compacted);
    }

    // 2. Content filter (never retry automatically).
    if err_lower.contains("content_filter") || err_lower.contains("blocked by safety") || err_lower.contains("output blocked by content filtering") {
        return (AgentState::ContentFiltered { detail: tail_summary(&error_surface, 3) }, compacted);
    }

    // 3. Capacity (HTTP 503 / overloaded / real Antigravity capacity phrase) strictly separated from QuotaExhausted!
    if err_lower.contains("503 service unavailable")
        || err_lower.contains("overloaded_error")
        || err_lower.contains("model is currently overloaded")
        || err_lower.contains("no capacity available for model")
        || err_lower.contains("high demand")
        || err_lower.contains("capacity_exhausted")
    {
        return (AgentState::ProviderCapacity { provider: cli.provider_name().into(), retry_after_secs: Some(30), detail: tail_summary(&error_surface, 3) }, compacted);
    }

    // 4. Real quota exhaustion (triggers tree-wide quota pause policy).
    if err_lower.contains("usage limit reached") || err_lower.contains("quota exceeded") || err_lower.contains("you've hit your limit") || err_lower.contains("rate limit exceeded for account") {
        return (AgentState::QuotaExhausted { provider: cli.provider_name().into(), account: None, reset_at: None, detail: tail_summary(&error_surface, 3) }, compacted);
    }

    // 5. Codex slow-response model-switch menu (never auto-switch to faster model!).
    if cli == CliKind::Codex && (lower.contains("taking longer than expected") || lower.contains("switch to a faster model")) {
        let options = extract_numbered_options(screen_text);
        return (AgentState::SlowResponseMenu { options, raised_at: now_ms() }, compacted);
    }

    // 6. Codex mid-turn queued question (matches real Codex TUI chrome: "Queued follow-up inputs",
    // "1 question", "shift+← to answer", etc.).
    if cli == CliKind::Codex
        && (lower.contains("queued follow-up inputs")
            || lower.contains("shift+← to answer")
            || lower.contains("shift+left to answer")
            || lower.contains("queued question")
            || (lower.contains("question") && lower.contains("shift+←"))
            || (lower.contains("queued:") && lower.contains('?')))
    {
        let prompt = tail_summary(screen_text, 6);
        let qid = match prev_state {
            AgentState::QueuedQuestion(prev) => prev.question_id.clone(),
            _ => new_id(),
        };
        return (AgentState::QueuedQuestion(QuestionBox { question_id: qid, prompt, options: extract_numbered_options(screen_text), queued: true, raised_at: now_ms() }), compacted);
    }

    // 7. Structured approval boxes across Claude, Codex, and Antigravity.
    if let Some(mut approval) = extract_approval_box(screen_text) {
        // Keep the existing approval_id stable across redraws / ticking spinners!
        if let AgentState::WaitingApproval(prev) = prev_state {
            let same_cmd = prev.tool == approval.tool && prev.command.is_some() && prev.command == approval.command;
            let same_shape = prev.tool == approval.tool
                && prev.command.is_none()
                && approval.command.is_none()
                && prev.choices.len() == approval.choices.len()
                && prev.choices.first().map(|c| c.label.as_str()) == approval.choices.first().map(|c| c.label.as_str());
            if same_cmd || same_shape {
                approval.approval_id = prev.approval_id.clone();
                approval.raised_at = prev.raised_at;
                approval.reraise_count = prev.reraise_count;
            }
        }
        return (AgentState::WaitingApproval(approval), compacted);
    }

    // 8. Delegate standard Working/Blocked/Idle detection to `olo-agent-screen`.
    let mapped = match cli {
        CliKind::Claude => Some(olo_agent_screen::Agent::Claude),
        CliKind::Codex => Some(olo_agent_screen::Agent::Codex),
        CliKind::Antigravity => Some(olo_agent_screen::Agent::Antigravity),
        CliKind::Pi | CliKind::Command => None,
    };
    if let Some(agent_kind) = mapped {
        match olo_agent_screen::classify(agent_kind, screen_text) {
            olo_agent_screen::State::Working => (AgentState::Working, compacted),
            olo_agent_screen::State::Blocked => {
                let qid = match prev_state {
                    AgentState::WaitingQuestion(prev) => prev.question_id.clone(),
                    _ => new_id(),
                };
                (
                    AgentState::WaitingQuestion(QuestionBox {
                        question_id: qid,
                        prompt: tail_summary(screen_text, 8),
                        options: extract_numbered_options(screen_text),
                        queued: false,
                        raised_at: now_ms(),
                    }),
                    compacted,
                )
            }
            olo_agent_screen::State::Idle => (AgentState::Idle, compacted),
        }
    } else if cli == CliKind::Pi {
        // First-class Pi TUI state detection (idle prompt vs active streaming/thinking spinner).
        let tail_lines: Vec<&str> = screen_text.lines().rev().take(8).collect();
        let active_spinner = tail_lines.iter().any(|l| {
            let t = l.trim();
            t.contains("Working")
                || t.contains("Thinking")
                || t.contains("Esc to interrupt")
                || t.contains("⠋")
                || t.contains("⠙")
                || t.contains("⠹")
                || t.contains("⠸")
                || t.contains("⠼")
                || t.contains("⠴")
        });
        let at_prompt = tail_lines.iter().any(|l| {
            let t = l.trim();
            t == ">" || t == "❯" || t.starts_with("> ") || t.starts_with("❯ ") || t.contains("Enter to send")
        });
        if active_spinner {
            (AgentState::Working, compacted)
        } else if at_prompt {
            (AgentState::Idle, compacted)
        } else {
            (AgentState::Working, compacted)
        }
    } else {
        (AgentState::Working, compacted)
    }
}

/// Extract a structured [`ApprovalBox`] (tool, command, choices with `changes_mode` flags).
/// Requires genuine harness approval chrome so regular numbered lists in assistant output
/// can NEVER falsely trigger Auto Approve!
fn extract_approval_box(screen_text: &str) -> Option<ApprovalBox> {
    let lines: Vec<&str> = screen_text.lines().rev().take(28).collect::<Vec<_>>().into_iter().rev().collect();
    let tail = lines.join("\n");
    let lower = tail.to_ascii_lowercase();
    let has_prompt_chrome = lower.contains("do you want to proceed")
        || lower.contains("would you like to run")
        || lower.contains("allow this tool")
        || lower.contains("approve command")
        || lower.contains("yes, and don't ask again")
        || lower.contains("yes, and don’t ask again")
        || lower.contains("trust this folder")
        || ((lower.contains("esc to cancel") || lower.contains("enter to select") || lower.contains("press enter to confirm")) && lower.contains("1. ") && lower.contains("2. "));
    if !has_prompt_chrome {
        return None;
    }

    let raw_opts = extract_numbered_options(&tail);
    let mut choices = Vec::new();
    for (idx, label) in raw_opts.into_iter().enumerate() {
        let ll = label.to_ascii_lowercase().replace('’', "'");
        let changes_mode = ll.contains("don't ask again") || ll.contains("always allow") || ll.contains("allow for this session") || ll.contains("auto-accept") || ll.contains("switch mode");
        let is_reject = ll.starts_with("no") || ll.contains("cancel") || ll.contains("reject") || ll.contains("deny") || ll.contains("exit");
        let safe_once = !changes_mode && !is_reject && (ll.starts_with("yes") || ll.contains("allow once") || ll.contains("run") || ll.contains("continue"));
        choices.push(ApprovalChoice { index: idx + 1, label, changes_mode, safe_once, is_reject });
    }
    if choices.is_empty() {
        choices.push(ApprovalChoice { index: 1, label: "Yes (once)".into(), changes_mode: false, safe_once: true, is_reject: false });
        choices.push(ApprovalChoice { index: 2, label: "No".into(), changes_mode: false, safe_once: false, is_reject: true });
    }

    let command = lines
        .iter()
        .map(|l| l.trim())
        .find(|l| l.starts_with("$ ") || l.starts_with("Bash(") || l.starts_with("Command:"))
        .map(|l| l.trim_start_matches("$ ").trim_start_matches("Command:").trim().to_owned());
    let tool = if lower.contains("bash") || command.is_some() {
        Some("bash".into())
    } else if lower.contains("edit") || lower.contains("write") {
        Some("edit".into())
    } else {
        None
    };

    Some(ApprovalBox { approval_id: new_id(), tool, command, summary: tail_summary(&tail, 4), choices, raw_box: tail, raised_at: now_ms(), reraise_count: 0 })
}

/// Evaluate deterministic per-agent allow rules against an [`ApprovalBox`].
/// Returns the safe `--once` choice index if a rule explicitly matches (never a mode-changing choice!).
pub fn matches_allow_rule(rules: &[AllowRule], box_: &ApprovalBox) -> Option<usize> {
    if rules.is_empty() {
        return None;
    }
    let once_idx = box_.choices.iter().find(|c| c.safe_once && !c.changes_mode)?.index;
    let cmd = box_.command.as_deref().unwrap_or("");
    let tool = box_.tool.as_deref().unwrap_or("");
    for rule in rules {
        if let Some(ref rt) = rule.tool
            && !tool.eq_ignore_ascii_case(rt)
        {
            continue;
        }
        if let Some(ref prefix) = rule.command_prefix
            && !cmd.starts_with(prefix)
        {
            continue;
        }
        if let Some(ref path_prefix) = rule.path_prefix
            && !box_.raw_box.contains(path_prefix)
        {
            continue;
        }
        if rule.tool.is_some() || rule.command_prefix.is_some() || rule.path_prefix.is_some() {
            return Some(once_idx);
        }
    }
    None
}

/// Honest cross-CLI slash command for `compact` (None if unsupported by CLI).
pub fn compact_command(cli: CliKind) -> Option<&'static str> {
    match cli {
        CliKind::Claude => Some("/compact\r"),
        CliKind::Codex => Some("/compact\r"),
        CliKind::Antigravity => Some("/compact\r"),
        CliKind::Pi => Some("/compact\r"),
        CliKind::Command => None,
    }
}

/// Honest cross-CLI slash command for `set-effort` (None if unsupported live by CLI).
pub fn set_effort_command(cli: CliKind, effort: Effort) -> Option<String> {
    match cli {
        CliKind::Claude => Some(format!("/effort {}\r", effort.as_str())),
        CliKind::Codex => None, // Codex requires restart flag `-c model_reasoning_effort=...` rather than live slash command
        CliKind::Antigravity => Some(format!("/effort {}\r", effort.as_str())),
        CliKind::Pi => Some(format!("/thinking {}\r", effort.as_str())),
        CliKind::Command => None,
    }
}

fn extract_numbered_options(text: &str) -> Vec<String> {
    let mut opts = Vec::new();
    for line in text.lines() {
        let t = line.trim().trim_start_matches(['❯', '›', '>', '*', '•', ' ']);
        if let Some((num, rest)) = t.split_once('.')
            && num.trim().chars().all(|c| c.is_ascii_digit())
            && !num.trim().is_empty()
            && !rest.trim().is_empty()
        {
            opts.push(rest.trim().to_owned());
        }
    }
    opts
}

fn tail_summary(text: &str, max_lines: usize) -> String {
    let non_empty: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let start = non_empty.len().saturating_sub(max_lines);
    non_empty[start..].join(" | ")
}

fn count_lines(p: &Path) -> u64 {
    fs::read_to_string(p).map(|s| s.lines().count() as u64).unwrap_or(0)
}

fn file_mtime_ms(p: &Path) -> i64 {
    fs::metadata(p).and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_millis() as i64).unwrap_or(0)
}

fn sqlite_step_count(db_path: &Path) -> Option<u64> {
    let conn = Connection::open(db_path).ok()?;
    for table in ["steps", "messages", "events", "turns"] {
        if let Ok(n) = conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get::<_, i64>(0)) {
            return Some(n.max(0) as u64);
        }
    }
    Some(1)
}

fn find_file_containing(root: &Path, needle: &str, ext: &str) -> Option<PathBuf> {
    collect_files_with_ext(root, ext).into_iter().find(|p| p.file_name().and_then(|s| s.to_str()).is_some_and(|n| n.contains(needle)))
}

fn collect_files_with_ext(root: &Path, ext: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if !root.is_dir() {
        return out;
    }
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(dir) else { continue };
        for e in entries.flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().and_then(|s| s.to_str()) == Some(ext) {
                out.push(p);
            }
        }
    }
    out
}

fn extract_uuid_tail(stem: &str) -> Option<String> {
    // Match trailing 36-char UUID (8-4-4-4-12) if present.
    if stem.len() >= 36 {
        let tail = &stem[stem.len() - 36..];
        let parts: Vec<&str> = tail.split('-').collect();
        if parts.len() == 5 && [8, 4, 4, 4, 12].iter().zip(parts.iter()).all(|(&len, p)| p.len() == len && p.chars().all(|c| c.is_ascii_hexdigit())) {
            return Some(tail.to_owned());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn never_uses_continue_and_classifies_typed_states() {
        let m = AgentManifest::minimal("t1", "b-1", CliKind::Antigravity, "/var/tmp/repo");
        let argv = build_spawn_argv(&m, Some("conv-123"));
        assert!(argv.contains(&"--resume".to_owned()) && argv.contains(&"conv-123".to_owned()));
        assert!(!argv.iter().any(|a| a == "--continue" || a == "-c"));

        // Capacity 503 vs QuotaExhausted strictly separated!
        let (st_cap, _) = classify_screen(CliKind::Antigravity, "HTTP 503 Service Unavailable - overloaded", &AgentState::Working);
        assert!(matches!(st_cap, AgentState::ProviderCapacity { .. }));

        let (st_quota, _) = classify_screen(CliKind::Claude, "You've hit your limit - usage limit reached", &AgentState::Working);
        assert!(matches!(st_quota, AgentState::QuotaExhausted { .. }));

        // Codex slow-response menu detected distinctly.
        let (st_slow, _) = classify_screen(CliKind::Codex, "Taking longer than expected...\n1. Keep waiting\n2. Switch to a faster model", &AgentState::Working);
        assert!(matches!(st_slow, AgentState::SlowResponseMenu { .. }));

        // Structured approval box flags mode-changing choice and matches deterministic allow rule only on safe_once.
        let (st_app, _) = classify_screen(CliKind::Claude, "Do you want to proceed?\n$ git status --short\n1. Yes\n2. Yes, and don't ask again for git commands\n3. No", &AgentState::Working);
        let AgentState::WaitingApproval(box_) = st_app else { panic!("expected WaitingApproval") };
        assert!(box_.choices[0].safe_once && !box_.choices[0].changes_mode);
        assert!(box_.choices[1].changes_mode && !box_.choices[1].safe_once);
        let rules = vec![AllowRule { tool: Some("bash".into()), command_prefix: Some("git status".into()), path_prefix: None, note: None }];
        assert_eq!(matches_allow_rule(&rules, &box_), Some(1));
    }

    #[test]
    fn two_stage_verified_resume_and_claude_session_import() {
        let base = PathBuf::from("/var/tmp").join(format!("olo-resume-test-{}", new_id()));
        let src_home = base.join("src_home");
        let dst_home = base.join("dst_home");
        let src_cwd = "/home/sam/src/project";
        let dst_cwd = "/home/olo-agent-armada/src/project";
        let conv_id = "conv-abc-999";

        let src_dir = src_home.join(".claude/projects").join(claude_project_key(src_cwd));
        fs::create_dir_all(&src_dir).unwrap();
        let src_file = src_dir.join(format!("{conv_id}.jsonl"));
        fs::write(&src_file, format!("{{\"cwd\":\"{src_cwd}\",\"step\":1}}\n{{\"cwd\":\"{src_cwd}\",\"step\":2}}\n")).unwrap();

        let lin = import_session(CliKind::Claude, &src_home, &dst_home, conv_id, src_cwd, dst_cwd).unwrap();
        assert_eq!(lin.step_count, 2);

        // Stage 1 passes when conversation exists under target home.
        let p1 = verify_resume_stage1_loaded(CliKind::Claude, &dst_home, dst_cwd, conv_id, "Ready").unwrap();
        assert_eq!(p1.step_count, 2);

        // Stage 2 MUST FAIL if step count did not increment after turn 1!
        let err = verify_resume_stage2_progressed(CliKind::Claude, &dst_home, dst_cwd, conv_id, 2, Some(conv_id));
        assert!(matches!(err, Err(AgentState::ResumeMismatch { .. })));

        // Append step 3 -> Stage 2 now succeeds!
        let dst_file = dst_home.join(".claude/projects").join(claude_project_key(dst_cwd)).join(format!("{conv_id}.jsonl"));
        let mut content = fs::read_to_string(&dst_file).unwrap();
        assert!(content.contains(dst_cwd));
        content.push_str("{\"step\":3}\n");
        fs::write(&dst_file, content).unwrap();
        let p2 = verify_resume_stage2_progressed(CliKind::Claude, &dst_home, dst_cwd, conv_id, 2, Some(conv_id)).unwrap();
        assert_eq!(p2.step_count, 3);

        // First-class Pi harness: spawn flags, thinking/compact verbs, session import & state detection.
        let mut pi_m = AgentManifest::minimal("t1", "b-pi", CliKind::Pi, dst_cwd);
        pi_m.model = Some("ep/model-x".into());
        pi_m.effort = Some(Effort::Max);
        pi_m.policy.deny_tools = vec!["edit".into(), "write".into()];
        let pi_argv = build_spawn_argv(&pi_m, Some("pi-sess-42"));
        assert!(pi_argv.contains(&"--session-id".to_owned()) && pi_argv.contains(&"pi-sess-42".to_owned()));
        assert!(pi_argv.contains(&"--thinking".to_owned()) && pi_argv.contains(&"max".to_owned()));
        assert!(pi_argv.contains(&"--exclude-tools".to_owned()) && pi_argv.contains(&"edit,write".to_owned()));
        assert_eq!(compact_command(CliKind::Pi), Some("/compact\r"));
        assert_eq!(set_effort_command(CliKind::Pi, Effort::XHigh).as_deref(), Some("/thinking xhigh\r"));
        assert_eq!(classify_screen(CliKind::Pi, "Done.\n❯ ", &AgentState::Working).0, AgentState::Idle);
        assert_eq!(classify_screen(CliKind::Pi, "⠋ Thinking...", &AgentState::Idle).0, AgentState::Working);

        let pi_src = src_home.join(".pi/agent/sessions");
        fs::create_dir_all(&pi_src).unwrap();
        fs::write(pi_src.join("2026-12-03_pi-sess-42.jsonl"), format!("{{\"cwd\":\"{src_cwd}\"}}\n{{\"step\":2}}\n")).unwrap();
        let pi_lin = import_session(CliKind::Pi, &src_home, &dst_home, "pi-sess-42", src_cwd, dst_cwd).unwrap();
        assert_eq!(pi_lin.step_count, 2);

        // Full-permissions launch flags verified across all 4 harnesses.
        for (cli, expected_flag) in [
            (CliKind::Claude, "--dangerously-skip-permissions"),
            (CliKind::Codex, "--dangerously-bypass-approvals-and-sandbox"),
            (CliKind::Antigravity, "--dangerously-skip-permissions"),
            (CliKind::Pi, "--approve"),
        ] {
            let mut m = AgentManifest::minimal("t1", "lead", cli, dst_cwd);
            m.policy.full_permissions = true;
            m.policy.sandbox = Some("workspace-write".into());
            let argv = build_spawn_argv(&m, None);
            assert!(argv.contains(&expected_flag.to_owned()), "{cli:?}: missing {expected_flag} in {argv:?}");
            if cli == CliKind::Codex {
                assert!(!argv.contains(&"-s".to_owned()), "Codex full_permissions must not also pass -s sandbox");
            }
        }

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn claude_tool_use_progress_marks_non_final_until_end_turn_appended() {
        let base = std::path::PathBuf::from("/var/tmp").join(format!("olo-harness-endturn-{}", olo_armada_proto::new_id()));
        fs::create_dir_all(&base).unwrap();
        let transcript = base.join("conv-ready.jsonl");

        // Screen already looks idle, while Claude's transcript currently ends with a mid-turn `tool_use` progress text.
        let tool_use_line = r#"{"type":"assistant","message":{"role":"assistant","stop_reason":"tool_use","content":[{"type":"text","text":"Before sending, a final read of the READY report."},{"type":"tool_use","id":"t1","name":"Read","input":{}}]}}"#;
        fs::write(&transcript, format!("{tool_use_line}\n")).unwrap();

        let d1 = extract_last_assistant_message_detail(Some(&transcript), "❯ ").unwrap();
        assert_eq!(d1.text, "Before sending, a final read of the READY report.");
        assert!(!d1.is_final_turn, "tool_use progress message must be marked non-final");

        // Moments later, Claude flushes the real `end_turn` line carrying READY.
        let end_turn_line = r#"{"type":"assistant","message":{"role":"assistant","stop_reason":"end_turn","content":[{"type":"text","text":"READY FRM-fix ff7cda7ab\nAll checks passed."}]}}"#;
        fs::write(&transcript, format!("{tool_use_line}\n{end_turn_line}\n")).unwrap();

        let d2 = extract_last_assistant_message_detail(Some(&transcript), "❯ ").unwrap();
        assert_eq!(d2.text, "READY FRM-fix ff7cda7ab\nAll checks passed.");
        assert!(d2.is_final_turn, "end_turn message must be marked final");

        let _ = fs::remove_dir_all(&base);
    }
}
