//! `oa` — Agent & operator CLI for Olo Agent Armada (`olo-armadad`).
//!
//! Every subcommand supports `--json` and resolves live caller identity via
//! `olo-armadad` (never relying solely on a stale inherited env var).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Instant;

use olo_armada_proto::{
    AgentManifest, AgyLoginState, AuthLevel, BoardSection, CallerContext, CliKind, DEFAULT_HOST_USER, ENV_AGENT, ENV_SESSION, ENV_TREE, Effort, MessageEnvelope, Request, ResponseData, RpcEnvelope,
    TargetSelector, TreeManifest, UserIdentity, VaultFieldPayload, WaitState, new_id, now_ms,
};

use crate::provision::{format_authorized_key, setup_host};
use crate::quic_server::run_quic_bridge;
use crate::server::{default_socket_path, default_state_dir, run_daemon, unix_rpc};
use crate::stdio_bridge::run_stdio_bridge;

const HELP: &str = "\
oa — Olo Agent Armada CLI (host daemon: olo-armadad)

USAGE:
  oa <COMMAND> [ARGS...] [--json]

DAEMON & IDENTITY:
  oa status                                      Show daemon status, hold, trees & users
  oa whoami                                      Resolve live agent identity & fork status
  oa daemon start [--state-dir DIR] [--sock P]   Run olo-armadad in foreground
  oa daemon hold --until MS [--reason TEXT]      Hold daemon upgrades until epoch ms
  oa daemon unhold                               Clear daemon upgrade hold
  oa daemon setup-host [--user U] [--pubkey K] [--dry-run]
                                                 Provision olo-agent-armada user + systemd + sudoers

PERSISTENT AGENT TREE:
  oa tree list                                   List project trees
  oa tree create FILE.toml|json                  Create/update a tree from manifest file
  oa tree export TREE [--toml|--json]            Export tree manifest
  oa tree up TREE [--tag TAG] [--stagger-ms N]   Idempotent start/restore with staggering
  oa tree adopt TREE HANDLE [--from-fork]        Adopt tree ownership
  oa tree pause TREE [--tag T] [--provider P] [--message TEXT]
                                                 Pause agents with safe-point acks
  oa tree drain TREE [--tag T] [--provider P] [--message TEXT]
                                                 Drain agents to safe point
  oa tree restore TREE [--swap OLD=NEW] [--message TEXT]
                                                 Restore paused/drained agents (resumes via message unless swapped)

AGENTS:
  oa list [--tree TREE] [--tag TAG]              List agents with state, CPU/RAM, context% & notes
  oa agent add TREE HANDLE --cli CLI --cwd DIR [--model M] [--effort E] [--parent P] [--tag T]
               [--full-permissions] [--auto-approve] [--keep-going] [--allow-sudo] [--start]
  oa lead launch TREE --cli CLI --cwd DIR [--handle lead] [--model M] [--effort E]
               [--full-permissions] [--auto-approve] [--keep-going] [--allow-sudo]
  oa assist TREE HANDLE [--auto-approve on|off] [--keep-going on|off] [--full-permissions on|off] [--allow-sudo on|off]
  oa assist TREE HANDLE [--message TEXT] [--model ID|default] [--token-pool on|off]
                                                 Keep It Going's words (empty: the default) and, at its next
                                                 start, its model and the Token Pool: never restarts it
                                                 (the Token Pool turned on by a person alone)
  oa start TREE HANDLE                           Start or verified-resume an agent
  oa stop TREE HANDLE [--tree]                   Stop agent (never auto-prunes)
  oa prune TREE HANDLE                           Explicitly prune a stopped agent record
  oa fork TREE HANDLE [--as NEW_HANDLE]          Fork into a new read-only pane
  oa read TREE HANDLE [--lines N] [--raw]        Read screen/last message (redacted by default)
  oa ack-drain TREE HANDLE                       Acknowledge safe point during drain/pause
  oa wait-state TREE HANDLE STATE                working | waiting-for-lead | waiting-for-checks | waiting-for-lane:H
  oa status-note TREE HANDLE [TEXT]              Set/clear live sidebar status note (works in sandboxes)
  oa session import TREE HANDLE --cli CLI --from-home DIR --id CONV_ID --cwd DIR [--target-cwd DIR]

INBOX, MESSAGING & APPROVALS:
  oa watch TREE [--since SEQ] [--role ROLE] [--ack SEQ] [--auto-ack] [--timeout S] [--full]
                                                 Durable event inbox (standing boxes FIRST + explicit ack cursor)
  oa send TREE [--tag TAG | HANDLE...] TEXT [--pin]
                                                 Send to one or tagged group with per-agent receipts
                                                 (--pin: kept as a reminder too). A person's one line
                                                 starting with “/” is given as the harness's own command
  oa tell TREE/HANDLE TEXT [--file PATH] [--reply-to SID] [--relayed-from PERSON]
                                                 A message by durable identity, marked as its sender's:
                                                 an agent's own, or a person's it passes on (--relayed-from,
                                                 agents only); from a person's shell, the person's
  oa inbox TREE HANDLE [--pinned]                List agent durable inbox (--pinned: its reminders)
  oa inbox unpin TREE HANDLE ITEM_ID             Remove a reminder (as oa reminder rm)
  oa reminder list TREE HANDLE                   An agent's reminders: given to it again, under the
                                                 line of who set each, each time it compacts
  oa reminder add TREE HANDLE TEXT|--file PATH [--now]
                                                 Set one (--now: given at once too, as a message)
  oa reminder edit TREE HANDLE ID TEXT|--file PATH
                                                 Change its words (yours from then on)
  oa reminder rm TREE HANDLE ID                  Remove one (a person's, by a person alone)
  oa reminder give TREE HANDLE ID                Give it again now (once a box it waits on is answered)
  oa approve TREE HANDLE APPROVAL_ID CHOICE [--allow-mode-change] [--reason TEXT]
  oa answer TREE HANDLE QUESTION_ID TEXT         Answer standing or queued question
  oa slow-menu TREE HANDLE --keep-waiting|--switch-faster
  oa key TREE HANDLE KEY                         Send a named key (enter, esc, shift-left, y, 2, ctrl-c...)
  oa hook claude                                 Run by Claude Code's hooks the daemon gives it (not by hand):
                                                 the report on stdin, to the daemon, 1.5 s at most; always exits 0

UNIFIED VERBS:
  oa verb TREE HANDLE compact                    Compact conversation (refuses mid-turn/on-box)
  oa verb TREE HANDLE set-effort LEVEL           Set effort & persist to manifest (honest if unsupported)
  oa verb TREE HANDLE context                    Read structured token/context/cache usage

DAEMON JOB RUNNER, RESOURCE SLOTS & STATUS BOARD:
  oa job run TREE NAME [--lock L] [--slot S] [--cwd DIR] [--out FILE] [--retry-on-capacity] -- CMD...
  oa job list TREE | oa job wait JOB_ID [--timeout S] | oa job cancel JOB_ID
  oa slot list | oa slot set NAME CAPACITY | oa slot exec NAME [--timeout S] -- CMD...
  oa board get TREE | oa board add TREE SECTION TEXT [--owner H] | oa board rm TREE ENTRY_ID
  oa board move TREE ENTRY_ID SECTION [--owner H]

AGENT PINS (small windows of an agent's own making, pinned in the app; the skill has the blocks):
  oa pin set TREE NAME [--title T] [--view JSON|FILE|-] [--data JSON|FILE|-] [--owner H]
                                                 Make a pin or set it again (what isn't given stays)
  oa pin data TREE NAME JSON|FILE|- [--merge]    Set what a pin shows (--merge: only the keys given)
  oa pin list TREE | oa pin rm TREE NAME

FILES BOTH WAYS (send a file to the person; a file the person pasted):
  oa file send PATH… [--note TEXT]               Send files to the people of your tree: kept on the
        host for them, shown in Olo Agent Armada, till removed (1 GB a file, 4 GB a tree); each
        says its item's id
  oa file list TREE | oa file rm TREE ITEM…      What was sent (the lead: all; an agent: its own)
        A file the person pasted or dropped into your terminal is in your own folder, read-only,
        its path typed at your prompt (…/agents/ID/files/NAME): read it there, copy it to change it;
        it goes once older than the tree's retention_days, so copy what you need longer than that
  oa file pasted TREE HANDLE [--rm NAME… | --all]
                                                 A person's: what was pasted into an agent (name,
        size, when), and removing it (the folder holds 4 GB)

REMOTE TOKEN POOL & AGENT SCREENS:
  oa pool status                                 The host's Token Pool: accounts, quota left, use
  oa pool enable ID | oa pool disable ID | oa pool rm ID
  oa screen list | oa screen start NAME [--width W] [--height H] [--assign HANDLE] [-- CMD...]
        a real Olo screen on this host (Agent Screens, set up from the app); started by an
        agent it is that agent's. Drive it with olo-screen (look, tree, click, type, run: olo-screen --help)
  oa screen stop NAME | oa screen assign NAME [HANDLE] | oa screen paste-secret TREE HANDLE NAME op://...
  oa screen vault NAME | oa screen fill NAME ITEM_ID [FIELD]     a shared password typed into the screen

SCOPED LEAD & SUBAGENT PASSWORDS VAULT (AUTO-FLOWS TO AGENT SCREENS):
  oa vault list TREE [--agent HANDLE]            List Lead Vault (or a subagent's scoped vault)
  oa vault import TREE op://VAULT/ITEM           Import item from local Olo Passwords / 1Password into Lead Vault
  oa vault add TREE TITLE [--username U] [--password-stdin] [--url URL] [--category C]
  oa vault rm TREE ITEM_ID                       Remove item & revoke all shares/screen access
  oa vault grant TREE ITEM_ID --to SUBAGENT [--ttl 30m|--ttl-secs N] [--fields a,b] [--note TEXT]
  oa vault revoke TREE GRANT_ID                  Immediately revoke subagent + Agent Screen access
  oa vault get TREE ITEM_ID [--field KEY]        Read authorized secret field or item JSON

PROVIDERS, TOKEN POOL & DIRECT ACCOUNT SIGN-IN:
  oa provider list                               Show all 4 harnesses (Token Pool on/off & direct sign-in)
  oa provider pool <claude|codex|pi> on|off      Toggle Token Pool for a harness (auto-restarts & resumes live agents)
  oa provider login <claude|codex|agy>           Interactive direct sign-in / switch account (auto-restarts & resumes)
  oa agy status | oa agy login                   Shortcuts for Antigravity direct sign-in
";

pub fn run_from_args(args: Vec<String>) -> i32 {
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help" | "help") {
        print!("{HELP}");
        return 0;
    }
    if matches!(args[0].as_str(), "-V" | "--version") {
        println!("oa / olo-armadad {}", env!("CARGO_PKG_VERSION"));
        return 0;
    }

    // Internal daemon subcommands (`olo-armadad daemon` / `quic-bridge` / `stdio-bridge`).
    if args[0] == "daemon" && args.get(1).is_none_or(|a| a.starts_with('-')) {
        return run_daemon_cmd(&args[1..]);
    }
    if args[0] == "quic-bridge" {
        return run_quic_bridge_cmd(&args[1..]);
    }
    if args[0] == "stdio-bridge" {
        return run_stdio_bridge_cmd(&args[1..]);
    }
    // (`screen-relay [--once] RUN HELPER-ID ARGS...`: the app watching an agent's screen;
    // `--once`, a command of the helper's whose end it waits for.)
    if args[0] == "screen-relay" {
        let once = args.get(1).is_some_and(|a| a == "--once");
        let at = if once { 2 } else { 1 };
        let (Some(run), Some(helper)) = (args.get(at), args.get(at + 1)) else {
            eprintln!("olo-armadad screen-relay: say [--once] RUN HELPER-ID ARGS...");
            return 2;
        };
        return match crate::stdio_bridge::screen_relay(&default_socket_path(), run, helper, &args[at + 2..], once) {
            Ok(code) => code,
            Err(why) => {
                eprintln!("olo-armadad screen-relay: {why}");
                1
            }
        };
    }
    if args[0] == "setup-host" {
        return run_setup_host_cmd(&args[1..]);
    }
    // (A harness's hook, given by the daemon as it started the agent: see `run_hook`.)
    if args[0] == "hook" {
        return run_hook(args.get(1).map(String::as_str).unwrap_or_default(), &crate::server::default_socket_path());
    }

    let json_out = args.iter().any(|a| a == "--json");
    let clean: Vec<String> = args.into_iter().filter(|a| a != "--json").collect();
    if clean.is_empty() {
        print!("{HELP}");
        return 0;
    }

    // Subcommands that run directly without an existing daemon.
    if clean[0] == "daemon" {
        match clean.get(1).map(String::as_str) {
            Some("start") => return run_daemon_cmd(&clean[2..]),
            Some("setup-host") => return run_setup_host_cmd(&clean[2..]),
            _ => {}
        }
    }

    if clean[0] == "agy" && clean.get(1).map(String::as_str) == Some("login") && clean.len() == 2 && !json_out {
        return run_interactive_provider_login(CliKind::Antigravity);
    }
    if clean[0] == "provider" && clean.get(1).map(String::as_str) == Some("login") && clean.len() == 3 && !json_out {
        let Some(cli) = CliKind::parse(&clean[2]) else {
            eprintln!("error: unknown provider `{}` (expected claude|codex|agy)", clean[2]);
            return 2;
        };
        return run_interactive_provider_login(cli);
    }
    if clean[0] == "file" && clean.get(1).map(String::as_str) == Some("send") {
        return crate::file_cmd::send(&clean[2..], json_out);
    }
    if clean[0] == "slot" && clean.get(1).map(String::as_str) == Some("exec") {
        return run_slot_exec(&clean[2..]);
    }

    let req = match parse_request(&clean) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("error: {e}");
            return 2;
        }
    };

    let sock = default_socket_path();
    let uid = unsafe { libc::getuid() };
    let handle = std::env::var("USER").unwrap_or_else(|_| format!("uid-{uid}"));
    let caller = CallerContext {
        user: Some(UserIdentity { handle: handle.clone(), email: String::new(), display_name: handle, auth_level: AuthLevel::LocalPeer { uid } }),
        harness_session_id: std::env::var(ENV_SESSION).ok().filter(|s| !s.is_empty()),
        agent_hint: std::env::var(ENV_AGENT).ok().filter(|s| !s.is_empty()),
        tree_hint: std::env::var(ENV_TREE).ok().filter(|s| !s.is_empty()),
        pid: Some(std::process::id()),
        peer_pid: None,
        peer_uid: None,
        verified_from_socket: false,
        screen_token: std::env::var("OLO_ARMADA_SCREEN_TOKEN").ok().filter(|s| !s.is_empty()),
        principal: Default::default(),
        hello_before: None,
    };

    let env = RpcEnvelope { id: 1, caller, request: req };
    match unix_rpc(&sock, &env) {
        Ok(reply) => {
            if json_out {
                println!("{}", serde_json::to_string_pretty(&reply).unwrap_or_default());
                return if reply.ok { 0 } else { 1 };
            }
            if !reply.ok {
                eprintln!("error ({}): {}", reply.error_code.as_deref().unwrap_or("error"), reply.error.as_deref().unwrap_or("unknown error"));
                return 1;
            }
            if let Some(data) = reply.data {
                print_human(&data, clean.iter().any(|a| a == "--toml"), clean.iter().any(|a| a == "--full"));
            }
            0
        }
        Err(e) => {
            if json_out {
                println!("{}", serde_json::json!({ "ok": false, "error": e }));
            } else {
                eprintln!("error: {e}");
            }
            1
        }
    }
}

/// `oa hook HARNESS`: what a harness's hook says of its agent (its input, JSON), sent on
/// the agent's own socket (`sock`), and what the daemon answers printed for the harness.
/// It can never hang or fail a tool call: whatever goes wrong (no daemon, one handing
/// over, a refusal, input it can't read) and however long anything takes, it ends within
/// [`HOOK_DEADLINE`], says nothing and exits 0, and the harness does what it would have
/// without hooks. What it sends is the report's fields the daemon reads, a tool's input
/// left out where it weighs more than [`INPUT_MAX`].
///
/// [`HOOK_DEADLINE`]: olo_armada_core::engine::hooks::HOOK_DEADLINE
/// [`INPUT_MAX`]: olo_armada_core::engine::hooks::INPUT_MAX
pub fn run_hook(harness: &str, sock: &std::path::Path) -> i32 {
    use olo_armada_core::engine::hooks::{HOOK_DEADLINE, INPUT_MAX, REPORT_FIELDS, REPORT_MAX};
    use std::io::Read;
    let deadline = Instant::now() + HOOK_DEADLINE;
    let Some(harness) = CliKind::parse(harness) else { return 0 };
    let sock = sock.to_owned();
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    // (All of it on a thread of its own, waited for until the deadline and no longer: the
    // process ends then, the thread with it.)
    std::thread::spawn(move || {
        let mut input = Vec::new();
        if std::io::stdin().lock().take(REPORT_MAX as u64 + 1).read_to_end(&mut input).is_err() || input.len() > REPORT_MAX {
            return;
        }
        let Ok(serde_json::Value::Object(all)) = serde_json::from_slice::<serde_json::Value>(&input) else { return };
        let mut report: serde_json::Map<String, serde_json::Value> = all.into_iter().filter(|(k, _)| REPORT_FIELDS.contains(&k.as_str())).collect();
        if report.get("tool_input").is_some_and(|v| v.to_string().len() > INPUT_MAX) {
            report.insert("tool_input".into(), serde_json::json!({ "_cut": true }));
        }
        let caller = CallerContext { pid: Some(std::process::id()), ..Default::default() };
        let env = RpcEnvelope { id: 1, caller, request: Request::AgentHook { harness, report: serde_json::Value::Object(report) } };
        let Ok(mut stream) = std::os::unix::net::UnixStream::connect(&sock) else { return };
        let left = deadline.saturating_duration_since(Instant::now()).max(std::time::Duration::from_millis(1));
        let _ = stream.set_read_timeout(Some(left));
        let _ = stream.set_write_timeout(Some(left));
        let Ok(line) = serde_json::to_string(&env) else { return };
        if std::io::Write::write_all(&mut stream, format!("{line}\n").as_bytes()).is_err() {
            return;
        }
        let mut reply = String::new();
        if std::io::BufRead::read_line(&mut std::io::BufReader::new(stream), &mut reply).is_err() {
            return;
        }
        if let Ok(olo_armada_proto::RpcReply { ok: true, data: Some(ResponseData::HookAnswer { stdout: Some(out) }), .. }) = serde_json::from_str(&reply) {
            let _ = tx.send(out);
        }
    });
    if let Ok(out) = rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        // (Written, and a closed stdout let be: `println!` panics on one, exit 101, where
        // a hook always exits 0.)
        let _ = std::io::Write::write_all(&mut std::io::stdout().lock(), format!("{out}\n").as_bytes());
    }
    0
}

/// Where a person's message sent with `oa` comes from, as its agent is told ("[Message
/// from ben, sent from the oa command]").
const OA_PLACE: &str = "the oa command";

fn run_daemon_cmd(args: &[String]) -> i32 {
    let state_dir = flag_val(args, "--state-dir").map(PathBuf::from).unwrap_or_else(default_state_dir);
    let sock_path = flag_val(args, "--sock").map(PathBuf::from).unwrap_or_else(|| state_dir.join(olo_armada_proto::SOCKET_NAME));
    match run_daemon(state_dir, sock_path) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("olo-armadad: {e}");
            1
        }
    }
}

fn run_quic_bridge_cmd(args: &[String]) -> i32 {
    let sock = flag_val(args, "--sock").map(PathBuf::from).unwrap_or_else(default_socket_path);
    let user = flag_val(args, "--user").unwrap_or_else(|| "operator".into());
    let email = flag_val(args, "--email").unwrap_or_default();
    let display = flag_val(args, "--name").unwrap_or_else(|| user.clone());
    let key_fp = flag_val(args, "--key-fp");
    let bind = flag_val(args, "--bind");
    match run_quic_bridge(sock, user, email, display, key_fp, bind) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("quic-bridge: {e}");
            1
        }
    }
}

fn run_stdio_bridge_cmd(args: &[String]) -> i32 {
    let sock = flag_val(args, "--sock").map(PathBuf::from).unwrap_or_else(default_socket_path);
    let mode = flag_val(args, "--mode").unwrap_or_else(|| "rpc".into());
    let user = flag_val(args, "--user").unwrap_or_else(|| "operator".into());
    let email = flag_val(args, "--email").unwrap_or_default();
    let display = flag_val(args, "--name").unwrap_or_else(|| user.clone());
    let key_fp = flag_val(args, "--key-fp");
    let writer = flag_val(args, "--writer");
    match run_stdio_bridge(sock, &mode, user, email, display, key_fp, writer) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("stdio-bridge: {e}");
            1
        }
    }
}

fn run_setup_host_cmd(args: &[String]) -> i32 {
    let user = flag_val(args, "--user").unwrap_or_else(|| DEFAULT_HOST_USER.into());
    let bin = flag_val(args, "--bin").unwrap_or_else(|| std::env::current_exe().map(|p| p.to_string_lossy().to_string()).unwrap_or_else(|_| "/usr/local/bin/olo-armadad".into()));
    let allow_sudo = args.iter().any(|a| a == "--allow-sudo");
    let dry_run = args.iter().any(|a| a == "--dry-run");
    let mut keys = Vec::new();
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--pubkey" && i + 1 < args.len() {
            keys.push(format_authorized_key(&args[i + 1], None));
            i += 2;
        } else if args[i] == "--verified-pubkey" && i + 2 < args.len() {
            keys.push(format_authorized_key(&args[i + 2], Some(&args[i + 1])));
            i += 3;
        } else {
            i += 1;
        }
    }
    match setup_host(&user, &keys, &bin, allow_sudo, dry_run) {
        Ok(msg) => {
            println!("{msg}");
            0
        }
        Err(e) => {
            eprintln!("setup-host failed: {e}");
            1
        }
    }
}

fn parse_request(args: &[String]) -> Result<Request, String> {
    let a = |i: usize| args.get(i).map(String::as_str);
    match a(0) {
        Some("status") => Ok(Request::DaemonStatus),
        Some("whoami") => Ok(Request::WhoAmI { harness_session_id: std::env::var(ENV_SESSION).ok(), pid: Some(std::process::id()), agent_hint: std::env::var(ENV_AGENT).ok() }),
        Some("daemon") => match a(1) {
            Some("status") => Ok(Request::DaemonStatus),
            Some("hold") => {
                let until = flag_val(args, "--until").and_then(|s| s.parse::<i64>().ok()).ok_or("missing --until <epoch_ms>")?;
                Ok(Request::DaemonHold { until_epoch_ms: Some(until), reason: flag_val(args, "--reason") })
            }
            Some("unhold") => Ok(Request::DaemonHold { until_epoch_ms: None, reason: None }),
            _ => Err("usage: oa daemon start|status|hold|unhold|setup-host".into()),
        },
        Some("tree") => match a(1) {
            Some("list") => Ok(Request::TreeList),
            Some("create") => {
                let file = a(2).ok_or("usage: oa tree create FILE.toml|json")?;
                let raw = std::fs::read_to_string(file).map_err(|e| format!("read {file}: {e}"))?;
                let manifest: TreeManifest =
                    if file.ends_with(".json") { serde_json::from_str(&raw).map_err(|e| format!("parse JSON: {e}"))? } else { toml::from_str(&raw).map_err(|e| format!("parse TOML: {e}"))? };
                Ok(Request::TreeCreate { manifest })
            }
            Some("get") => Ok(Request::TreeGet { tree_id: a(2).ok_or("missing TREE")?.into() }),
            Some("export") => Ok(Request::TreeExport { tree_id: a(2).ok_or("missing TREE")?.into() }),
            Some("up") => Ok(Request::TreeUp { tree_id: a(2).ok_or("missing TREE")?.into(), tag: flag_val(args, "--tag"), stagger_ms: flag_val(args, "--stagger-ms").and_then(|s| s.parse().ok()) }),
            Some("adopt") => {
                Ok(Request::TreeAdopt { tree_id: a(2).ok_or("missing TREE")?.into(), new_owner_handle: a(3).ok_or("missing HANDLE")?.into(), from_fork: args.iter().any(|x| x == "--from-fork") })
            }
            Some("pause") | Some("drain") => {
                let pause_only = a(1) == Some("pause");
                let tree_id = a(2).ok_or("missing TREE")?.into();
                Ok(Request::TreeDrain {
                    selector: TargetSelector { tree_id, tag: flag_val(args, "--tag"), provider: flag_val(args, "--provider"), provider_account: flag_val(args, "--account"), ..Default::default() },
                    pause_only,
                    timeout_secs: flag_val(args, "--timeout").and_then(|s| s.parse().ok()).unwrap_or(120),
                    message: flag_val(args, "--message"),
                })
            }
            Some("restore") => {
                let tree_id = a(2).ok_or("missing TREE")?.into();
                let mut swap_account = BTreeMap::new();
                if let Some(sw) = flag_val(args, "--swap")
                    && let Some((old, new)) = sw.split_once('=')
                {
                    swap_account.insert(old.to_owned(), new.to_owned());
                }
                Ok(Request::TreeRestore {
                    selector: TargetSelector { tree_id, tag: flag_val(args, "--tag"), ..Default::default() },
                    swap_account,
                    stagger_ms: flag_val(args, "--stagger-ms").and_then(|s| s.parse().ok()),
                    message: flag_val(args, "--message"),
                })
            }
            _ => Err("usage: oa tree list|create|get|export|up|adopt|pause|drain|restore".into()),
        },
        Some("list") => Ok(Request::AgentList { tree_id: flag_val(args, "--tree"), tag: flag_val(args, "--tag") }),
        Some("agent") if a(1) == Some("add") || a(1) == Some("upsert") => {
            let tree_id = a(2).ok_or("missing TREE")?;
            let handle = a(3).ok_or("missing HANDLE")?;
            let cli = flag_val(args, "--cli").and_then(|s| CliKind::parse(&s)).unwrap_or(CliKind::Claude);
            let cwd = flag_val(args, "--cwd").unwrap_or_else(|| ".".into());
            let mut m = AgentManifest::minimal(tree_id, handle, cli, cwd);
            m.model = flag_val(args, "--model");
            m.effort = flag_val(args, "--effort").and_then(|s| Effort::parse(&s));
            m.parent_handle = flag_val(args, "--parent");
            m.role = flag_val(args, "--role");
            m.kind = flag_val(args, "--kind");
            m.provider_account = flag_val(args, "--account");
            if let Some(t) = flag_val(args, "--tag") {
                m.tags.push(t);
            }
            if args.iter().any(|x| x == "--full-permissions") {
                m.policy.full_permissions = true;
            }
            if args.iter().any(|x| x == "--auto-approve") {
                m.policy.auto_approve = true;
            }
            if args.iter().any(|x| x == "--keep-going") {
                m.policy.keep_going = true;
            }
            if args.iter().any(|x| x == "--allow-sudo") {
                m.policy.allow_sudo = true;
            }
            if let Some(pos) = args.iter().position(|x| x == "--") {
                m.flags = args[pos + 1..].to_vec();
            }
            Ok(Request::AgentUpsert { manifest: m, start_now: args.iter().any(|x| x == "--start") })
        }
        Some("lead") if a(1) == Some("launch") => {
            let tree_id = a(2).ok_or("missing TREE")?;
            let handle = flag_val(args, "--handle").unwrap_or_else(|| "lead".into());
            let cli = flag_val(args, "--cli").and_then(|s| CliKind::parse(&s)).unwrap_or(CliKind::Claude);
            let cwd = flag_val(args, "--cwd").unwrap_or_else(|| ".".into());
            let mut m = AgentManifest::minimal(tree_id, &handle, cli, &cwd);
            m.role = Some("lead".into());
            m.model = flag_val(args, "--model");
            m.effort = flag_val(args, "--effort").and_then(|s| Effort::parse(&s));
            m.policy.full_permissions = args.iter().any(|x| x == "--full-permissions");
            m.policy.auto_approve = args.iter().any(|x| x == "--auto-approve");
            m.policy.keep_going = args.iter().any(|x| x == "--keep-going");
            m.policy.allow_sudo = args.iter().any(|x| x == "--allow-sudo");
            Ok(Request::AgentUpsert { manifest: m, start_now: true })
        }
        Some("assist") => {
            let tree_id = a(1).ok_or("missing TREE")?.to_owned();
            let handle = a(2).ok_or("missing HANDLE")?.to_owned();
            // (The settings that take effect without a restart, through the request the app's
            // Advanced… window uses: `--message` alone with them.)
            let (model, token_pool) = (flag_val(args, "--model"), flag_val(args, "--token-pool"));
            let switches = ["--auto-approve", "--keep-going", "--full-permissions", "--allow-sudo"].iter().any(|f| args.iter().any(|x| x == f));
            if model.is_some() || token_pool.is_some() || (!switches && flag_val(args, "--message").is_some()) {
                if switches {
                    return Err("give --model and --token-pool apart from --auto-approve, --keep-going, --full-permissions and --allow-sudo: one `oa assist` each".into());
                }
                let allow_token_pool = match token_pool.as_deref() {
                    None => None,
                    Some(v) => Some(parse_on_off(v).ok_or("--token-pool takes on or off")?),
                };
                return Ok(Request::AgentSetAdvanced {
                    tree_id,
                    handle,
                    keep_going_message: flag_val(args, "--message"),
                    model: model.map(|m| if m == "default" { String::new() } else { m }),
                    allow_token_pool,
                });
            }
            Ok(Request::AgentSetAssist {
                tree_id,
                handle,
                auto_approve: flag_val(args, "--auto-approve").and_then(|s| parse_on_off(&s)),
                keep_going: flag_val(args, "--keep-going").and_then(|s| parse_on_off(&s)),
                full_permissions: flag_val(args, "--full-permissions").and_then(|s| parse_on_off(&s)),
                allow_sudo: flag_val(args, "--allow-sudo").and_then(|s| parse_on_off(&s)),
                keep_going_message: flag_val(args, "--message"),
            })
        }
        Some("start") => Ok(Request::AgentStart { tree_id: a(1).ok_or("missing TREE")?.into(), handle: a(2).ok_or("missing HANDLE")?.into() }),
        Some("stop") => Ok(Request::AgentStop { tree_id: a(1).ok_or("missing TREE")?.into(), handle: a(2).ok_or("missing HANDLE")?.into(), tree_subtree: args.iter().any(|x| x == "--tree") }),
        Some("prune") => Ok(Request::AgentPrune { tree_id: a(1).ok_or("missing TREE")?.into(), handle: a(2).ok_or("missing HANDLE")?.into() }),
        Some("fork") => Ok(Request::AgentFork { tree_id: a(1).ok_or("missing TREE")?.into(), handle: a(2).ok_or("missing HANDLE")?.into(), new_handle: flag_val(args, "--as") }),
        Some("read") => Ok(Request::AgentRead {
            tree_id: a(1).ok_or("missing TREE")?.into(),
            handle: a(2).ok_or("missing HANDLE")?.into(),
            lines: flag_val(args, "--lines").and_then(|s| s.parse().ok()).unwrap_or(120),
            raw: args.iter().any(|x| x == "--raw"),
        }),
        Some("ack-drain") => Ok(Request::AgentAckDrain { tree_id: a(1).ok_or("missing TREE")?.into(), handle: a(2).ok_or("missing HANDLE")?.into() }),
        Some("wait-state") => {
            let ws_raw = a(3).ok_or("missing STATE")?;
            let wait_state = if ws_raw == "working" {
                WaitState::Working
            } else if ws_raw == "waiting-for-lead" {
                WaitState::WaitingForLead
            } else if ws_raw == "waiting-for-checks" {
                WaitState::WaitingForChecks
            } else if let Some(lane) = ws_raw.strip_prefix("waiting-for-lane:") {
                WaitState::WaitingForLane(lane.to_owned())
            } else {
                WaitState::Custom(ws_raw.to_owned())
            };
            Ok(Request::AgentSetWaitState { tree_id: a(1).ok_or("missing TREE")?.into(), handle: a(2).ok_or("missing HANDLE")?.into(), wait_state })
        }
        Some("status-note") => Ok(Request::AgentSetStatusNote { tree_id: a(1).ok_or("missing TREE")?.into(), handle: a(2).ok_or("missing HANDLE")?.into(), note: a(3).map(str::to_owned) }),
        Some("session") if a(1) == Some("import") => Ok(Request::SessionImport {
            tree_id: a(2).ok_or("missing TREE")?.into(),
            handle: a(3).ok_or("missing HANDLE")?.into(),
            cli: flag_val(args, "--cli").and_then(|s| CliKind::parse(&s)).ok_or("missing --cli")?,
            source_home: flag_val(args, "--from-home").ok_or("missing --from-home")?,
            conversation_id: flag_val(args, "--id").ok_or("missing --id")?,
            source_cwd: flag_val(args, "--cwd").ok_or("missing --cwd")?,
            target_cwd: flag_val(args, "--target-cwd"),
        }),
        Some("watch") => Ok(Request::Watch {
            tree_id: a(1).ok_or("missing TREE")?.into(),
            since: flag_val(args, "--since").and_then(|s| s.parse().ok()),
            role_cursor: flag_val(args, "--role"),
            kinds: Vec::new(),
            timeout_secs: flag_val(args, "--timeout").and_then(|s| s.parse().ok()).unwrap_or(60),
            limit: flag_val(args, "--limit").and_then(|s| s.parse().ok()).unwrap_or(100),
            ack_seq: flag_val(args, "--ack").and_then(|s| s.parse().ok()),
            auto_ack: args.iter().any(|x| x == "--auto-ack"),
        }),
        Some("send") => {
            let tree_id = a(1).ok_or("missing TREE")?.to_owned();
            let mut tag: Option<String> = None;
            let mut pin = false;
            let mut positionals: Vec<String> = Vec::new();
            let mut i = 2;
            while i < args.len() {
                if args[i] == "--tag" && i + 1 < args.len() {
                    tag = Some(args[i + 1].clone());
                    i += 2;
                } else if args[i] == "--pin" {
                    pin = true;
                    i += 1;
                } else if args[i] == "--" {
                    positionals.extend(args[i + 1..].iter().cloned());
                    break;
                } else {
                    positionals.push(args[i].clone());
                    i += 1;
                }
            }
            let text = positionals.pop().ok_or("missing TEXT")?;
            let handles = if tag.is_some() { Vec::new() } else { positionals };
            let uid = unsafe { libc::getuid() };
            let user_h = std::env::var("USER").unwrap_or_else(|_| "operator".into());
            let envelope = MessageEnvelope::Human { user: UserIdentity { handle: user_h.clone(), email: String::new(), display_name: user_h, auth_level: AuthLevel::LocalPeer { uid } }, place: None };
            // (A person's said to the agent as sent from here; an agent's is its own.)
            Ok(Request::Send { selector: TargetSelector { tree_id, handles, tag, ..Default::default() }, text, envelope, pin, place: Some(OA_PLACE.into()) })
        }
        Some("tell") => {
            let target = a(1).ok_or("usage: oa tell TREE/HANDLE TEXT")?;
            let (target_tree, target_handle) = target.split_once('/').ok_or("target must be TREE/HANDLE")?;
            let text = if let Some(fp) = flag_val(args, "--file") { std::fs::read_to_string(&fp).map_err(|e| format!("read {fp}: {e}"))? } else { a(2).ok_or("missing TEXT or --file")?.to_owned() };
            let sender_agent = std::env::var(ENV_AGENT).unwrap_or_else(|_| "cli".into());
            let sender_tree = std::env::var(ENV_TREE).unwrap_or_else(|_| target_tree.to_owned());
            let sender_session_id = std::env::var(ENV_SESSION).unwrap_or_default();
            let envelope = if let Some(person) = flag_val(args, "--relayed-from") {
                MessageEnvelope::Relayed { original_person: person, via_agent: sender_agent, via_session_id: sender_session_id }
            } else {
                MessageEnvelope::Peer { sender_agent, sender_tree, sender_session_id, msg_id: new_id(), reply_to: flag_val(args, "--reply-to") }
            };
            Ok(Request::Tell {
                target_tree: target_tree.to_owned(),
                target_handle: target_handle.to_owned(),
                target_session_id: flag_val(args, "--reply-to"),
                text,
                envelope,
                place: Some(OA_PLACE.into()),
            })
        }
        Some("inbox") => {
            if a(1) == Some("unpin") {
                Ok(Request::InboxUnpin { tree_id: a(2).ok_or("missing TREE")?.into(), handle: a(3).ok_or("missing HANDLE")?.into(), item_id: a(4).ok_or("missing ITEM_ID")?.into() })
            } else {
                Ok(Request::InboxList { tree_id: a(1).ok_or("missing TREE")?.into(), handle: a(2).ok_or("missing HANDLE")?.into(), pinned_only: args.iter().any(|x| x == "--pinned") })
            }
        }
        Some("reminder") => {
            let (tree_id, handle) = (a(2).ok_or("missing TREE")?.to_owned(), a(3).ok_or("missing HANDLE")?.to_owned());
            // (The words from `at` on: one TEXT or `--file PATH`, and `--now` where it's
            // taken, in any order. "--now" before the words read as no words given.)
            let words = |at: usize, now_taken: bool| -> Result<(String, bool), String> {
                let (mut text, mut file, mut now) = (None, None, false);
                let mut rest = args.iter().skip(at);
                while let Some(word) = rest.next() {
                    match word.as_str() {
                        "--now" if now_taken => now = true,
                        "--file" => file = Some(rest.next().filter(|p| !p.starts_with("--")).ok_or("--file needs a PATH")?.clone()),
                        // (Words that begin so are taken for an option: in a file they're words.)
                        w if w.starts_with("--") => {
                            return Err(format!("`{w}` isn’t an option here ({}): give words that begin with “--” in a file, with --file PATH", if now_taken { "--file or --now" } else { "--file" }));
                        }
                        _ if text.is_some() => return Err("one TEXT: quote words with spaces in them".into()),
                        _ => text = Some(word.clone()),
                    }
                }
                let text = match (text, file) {
                    (Some(text), None) => text,
                    (None, Some(fp)) => std::fs::read_to_string(&fp).map_err(|e| format!("read {fp}: {e}"))?,
                    (Some(_), Some(_)) => return Err("TEXT or --file, not both".into()),
                    (None, None) => return Err("missing TEXT or --file".into()),
                };
                Ok((text, now))
            };
            let item_id = || a(4).map(str::to_owned).ok_or("missing ID");
            // (Always one: TREE and HANDLE after it were asked for above.)
            match a(1).unwrap_or_default() {
                "list" => Ok(Request::InboxList { tree_id, handle, pinned_only: true }),
                "add" => {
                    let (text, give_now) = words(4, true)?;
                    Ok(Request::ReminderAdd { tree_id, handle, text, give_now, place: Some(OA_PLACE.into()) })
                }
                "edit" => Ok(Request::ReminderEdit { tree_id, handle, item_id: item_id()?, text: words(5, false)?.0 }),
                "rm" => Ok(Request::ReminderRemove { tree_id, handle, item_id: item_id()? }),
                "give" => Ok(Request::ReminderGive { tree_id, handle, item_id: item_id()? }),
                other => Err(format!("unknown `oa reminder {other}`: list, add, edit, rm or give")),
            }
        }
        Some("approve") => Ok(Request::Approve {
            tree_id: a(1).ok_or("missing TREE")?.into(),
            handle: a(2).ok_or("missing HANDLE")?.into(),
            approval_id: a(3).ok_or("missing APPROVAL_ID")?.into(),
            choice_index: a(4).and_then(|s| s.parse().ok()).ok_or("missing CHOICE index")?,
            allow_mode_change: args.iter().any(|x| x == "--allow-mode-change"),
            reason: flag_val(args, "--reason"),
        }),
        Some("answer") => Ok(Request::AnswerQuestion {
            tree_id: a(1).ok_or("missing TREE")?.into(),
            handle: a(2).ok_or("missing HANDLE")?.into(),
            question_id: a(3).ok_or("missing QUESTION_ID")?.into(),
            answer: a(4).ok_or("missing TEXT")?.into(),
        }),
        Some("slow-menu") => {
            Ok(Request::SlowMenuAction { tree_id: a(1).ok_or("missing TREE")?.into(), handle: a(2).ok_or("missing HANDLE")?.into(), keep_waiting: !args.iter().any(|x| x == "--switch-faster") })
        }
        Some("key") => Ok(Request::SendKey {
            tree_id: a(1).ok_or("missing TREE")?.into(),
            handle: a(2).ok_or("missing HANDLE")?.into(),
            key: a(3).ok_or("missing KEY (enter|esc|tab|shift-left|y|2|ctrl-c...)")?.into(),
        }),
        Some("verb") => {
            let tree_id = a(1).ok_or("missing TREE")?.to_owned();
            let handle = a(2).ok_or("missing HANDLE")?.to_owned();
            match a(3) {
                Some("compact") => Ok(Request::VerbCompact { tree_id, handle }),
                Some("set-effort") => {
                    let eff = a(4).and_then(Effort::parse).ok_or("missing/invalid effort level")?;
                    Ok(Request::VerbSetEffort { tree_id, handle, effort: eff })
                }
                Some("context") => Ok(Request::VerbContext { tree_id, handle }),
                _ => Err("usage: oa verb TREE HANDLE compact|set-effort LEVEL|context".into()),
            }
        }
        Some("job") => match a(1) {
            Some("run") => {
                let tree_id = a(2).ok_or("missing TREE")?.to_owned();
                let name = a(3).ok_or("missing NAME")?.to_owned();
                let pos = args.iter().position(|x| x == "--").ok_or("missing `-- CMD...`")?;
                let command = args[pos + 1..].to_vec();
                Ok(Request::JobRun {
                    tree_id,
                    name,
                    command,
                    cwd: flag_val(args, "--cwd").unwrap_or_else(|| ".".into()),
                    lock_name: flag_val(args, "--lock"),
                    slot_name: flag_val(args, "--slot"),
                    output_path: flag_val(args, "--out"),
                    retry_on_capacity: args.iter().any(|x| x == "--retry-on-capacity"),
                })
            }
            Some("list") => Ok(Request::JobList { tree_id: a(2).ok_or("missing TREE")?.into() }),
            Some("wait") => Ok(Request::JobWait { job_id: a(2).ok_or("missing JOB_ID")?.into(), timeout_secs: flag_val(args, "--timeout").and_then(|s| s.parse().ok()).unwrap_or(1800) }),
            Some("cancel") => Ok(Request::JobCancel { job_id: a(2).ok_or("missing JOB_ID")?.into() }),
            _ => Err("usage: oa job run|list|wait|cancel".into()),
        },
        Some("slot") => match a(1) {
            Some("list") => Ok(Request::SlotList),
            Some("set") => Ok(Request::SlotConfigure { name: a(2).ok_or("missing NAME")?.into(), capacity: a(3).and_then(|s| s.parse().ok()).ok_or("missing CAPACITY")? }),
            _ => Err("usage: oa slot list|set NAME CAPACITY".into()),
        },
        Some("file") => {
            let tree_id = a(2).map(str::to_owned).ok_or("missing TREE")?;
            match a(1) {
                Some("list" | "ls") => Ok(Request::DeliveryList { tree_id }),
                Some("rm") if args.len() > 3 => Ok(Request::DeliveryRemove { tree_id, item_ids: args[3..].to_vec() }),
                Some("pasted") => {
                    let handle = a(3).filter(|h| !h.starts_with("--")).map(str::to_owned).ok_or("missing HANDLE")?;
                    let all = args.iter().any(|x| x == "--all");
                    let names: Vec<String> = args.iter().skip_while(|x| *x != "--rm").skip(1).take_while(|x| !x.starts_with("--")).cloned().collect();
                    let rm = args.iter().any(|x| x == "--rm");
                    match (rm, all) {
                        (false, false) => Ok(Request::PastedList { tree_id, handle }),
                        (true, false) if !names.is_empty() => Ok(Request::PastedRemove { tree_id, handle, names, all: false }),
                        (false, true) => Ok(Request::PastedRemove { tree_id, handle, names: Vec::new(), all: true }),
                        _ => Err("usage: oa file pasted TREE HANDLE [--rm NAME… | --all]".into()),
                    }
                }
                _ => Err("usage: oa file send PATH… [--note TEXT] | oa file list TREE | oa file rm TREE ITEM… | oa file pasted TREE HANDLE [--rm NAME… | --all]".into()),
            }
        }
        Some("pin") => {
            // (A file's JSON, `-` for what is piped in, or the JSON itself.)
            let json = |what: &str, said: Option<String>| -> Result<Option<serde_json::Value>, String> {
                let Some(said) = said else { return Ok(None) };
                let text = if said == "-" {
                    let mut all = String::new();
                    std::io::Read::read_to_string(&mut std::io::stdin(), &mut all).map_err(|e| format!("reading the {what}: {e}"))?;
                    all
                } else if said.trim_start().starts_with(['{', '[', '"']) || said.parse::<f64>().is_ok() || matches!(said.as_str(), "null" | "true" | "false") {
                    said
                } else {
                    std::fs::read_to_string(&said).map_err(|e| format!("{said}: {e}"))?
                };
                serde_json::from_str(&text).map(Some).map_err(|e| format!("the {what} isn't JSON: {e}"))
            };
            let tree_id = || a(2).map(str::to_owned).ok_or("missing TREE");
            let name = || a(3).map(str::to_owned).ok_or("missing NAME");
            match a(1) {
                Some("list") => Ok(Request::PinList { tree_id: tree_id()?.to_owned() }),
                Some("set") => Ok(Request::PinSet {
                    tree_id: tree_id()?,
                    name: name()?,
                    title: flag_val(args, "--title"),
                    view: json("view", flag_val(args, "--view"))?,
                    data: json("data", flag_val(args, "--data"))?,
                    owner: flag_val(args, "--owner"),
                }),
                Some("data") => Ok(Request::PinData {
                    tree_id: tree_id()?,
                    name: name()?,
                    data: json("data", Some(a(4).ok_or("missing JSON (the data, a file of it, or - for what is piped in)")?.to_owned()))?.unwrap_or_default(),
                    merge: args.iter().any(|x| x == "--merge"),
                }),
                Some("rm") => Ok(Request::PinRemove { tree_id: tree_id()?, name: name()? }),
                _ => Err("usage: oa pin list TREE | set TREE NAME [--title T] [--view JSON|FILE|-] [--data JSON|FILE|-] [--owner H] | data TREE NAME JSON|FILE|- [--merge] | rm TREE NAME".into()),
            }
        }
        Some("board") => match a(1) {
            Some("get") => Ok(Request::BoardGet { tree_id: a(2).ok_or("missing TREE")?.into() }),
            Some("add") => Ok(Request::BoardAdd {
                tree_id: a(2).ok_or("missing TREE")?.into(),
                section: a(3).and_then(BoardSection::parse).ok_or("invalid section: doing|next|blocked_on|decisions_for_owner")?,
                text: a(4).ok_or("missing TEXT")?.into(),
                owner: flag_val(args, "--owner"),
            }),
            Some("rm") => Ok(Request::BoardRemove { tree_id: a(2).ok_or("missing TREE")?.into(), entry_id: a(3).ok_or("missing ENTRY_ID")?.into() }),
            Some("move") => Ok(Request::BoardMove {
                tree_id: a(2).ok_or("missing TREE")?.into(),
                entry_id: a(3).ok_or("missing ENTRY_ID")?.into(),
                section: a(4).and_then(BoardSection::parse).ok_or("invalid section: doing|next|blocked_on|decisions_for_owner")?,
                owner: flag_val(args, "--owner").map(Some),
            }),
            _ => Err("usage: oa board get|add|move|rm".into()),
        },
        Some("pool") => match a(1) {
            Some("status") => Ok(Request::PoolStatus),
            Some("enable") => Ok(Request::PoolAccountSetEnabled { account_id: a(2).ok_or("missing ID")?.into(), enabled: true }),
            Some("disable") => Ok(Request::PoolAccountSetEnabled { account_id: a(2).ok_or("missing ID")?.into(), enabled: false }),
            Some("rm") => Ok(Request::PoolAccountRemove { account_id: a(2).ok_or("missing ID")?.into() }),
            _ => Err("usage: oa pool status|enable ID|disable ID|rm ID (accounts are added by signing in, from Olo Agent Armada’s Token Pool window)".into()),
        },
        Some("screen") => match a(1) {
            Some("list") => Ok(Request::ScreenList),
            Some("create" | "start") => {
                let name = a(2).ok_or("missing NAME")?.to_owned();
                let cmd = args.iter().position(|x| x == "--").map(|p| args[p + 1..].to_vec());
                Ok(Request::ScreenCreate {
                    name,
                    width: flag_val(args, "--width").and_then(|s| s.parse().ok()).unwrap_or(1280),
                    height: flag_val(args, "--height").and_then(|s| s.parse().ok()).unwrap_or(800),
                    assign_agent: flag_val(args, "--assign"),
                    initial_command: cmd,
                })
            }
            Some("stop") => Ok(Request::ScreenStop { screen_id: a(2).ok_or("missing SCREEN_ID")?.into() }),
            Some("assign") => Ok(Request::ScreenAssign { screen_id: a(2).ok_or("missing SCREEN_ID")?.into(), agent_handle: a(3).map(str::to_owned) }),
            Some("paste-secret") => Ok(Request::ScreenPasteSecret {
                tree_id: a(2).ok_or("missing TREE")?.into(),
                handle: a(3).ok_or("missing HANDLE")?.into(),
                screen_id: a(4).ok_or("missing SCREEN_ID")?.into(),
                op_ref: a(5).ok_or("missing op:// REF")?.into(),
                secret_value: None,
            }),
            Some("vault") => Ok(Request::ScreenVaultList { screen_id: a(2).ok_or("missing SCREEN_ID")?.into() }),
            Some("fill") => {
                Ok(Request::ScreenVaultFill { screen_id: a(2).ok_or("missing SCREEN_ID")?.into(), item_id: a(3).ok_or("missing ITEM_ID")?.into(), field: a(4).unwrap_or("password").into() })
            }
            _ => Err("usage: oa screen list|start|stop|assign|paste-secret|vault|fill (a screen is driven with olo-screen: olo-screen --help)".into()),
        },
        Some("vault") => match a(1) {
            Some("list") => Ok(Request::VaultList { tree_id: a(2).ok_or("missing TREE")?.into(), agent_handle: flag_val(args, "--agent") }),
            Some("import") => {
                let tree_id = a(2).ok_or("missing TREE")?.to_owned();
                let op_ref = a(3).ok_or("missing op://VAULT/ITEM")?.to_owned();
                let imported = olo_armada_proto::op_cli::fetch_item(&op_ref, None).map_err(|e| format!("import from `op`: {e}"))?;
                Ok(Request::VaultImport {
                    tree_id,
                    title: imported.title,
                    category: imported.category,
                    url: imported.url,
                    username: imported.username,
                    source_op_ref: Some(imported.source_op_ref),
                    fields: imported.fields,
                })
            }
            Some("add") => {
                let tree_id = a(2).ok_or("missing TREE")?.to_owned();
                let title = a(3).ok_or("missing TITLE")?.to_owned();
                let username = flag_val(args, "--username");
                let password = if args.iter().any(|x| x == "--password-stdin") {
                    use std::io::Read;
                    let mut buf = String::new();
                    std::io::stdin().read_to_string(&mut buf).map_err(|e| format!("read password from stdin: {e}"))?;
                    let trimmed = buf.trim_end_matches(['\r', '\n']).to_owned();
                    (!trimmed.is_empty()).then_some(trimmed)
                } else {
                    flag_val(args, "--password")
                };
                let url = flag_val(args, "--url");
                let notes = flag_val(args, "--notes");
                let category = flag_val(args, "--category").unwrap_or_else(|| "LOGIN".into());
                let mut fields = Vec::new();
                if let Some(ref u) = username {
                    fields.push(VaultFieldPayload { key: "username".into(), label: "Username".into(), value: u.clone(), secret: false });
                }
                if let Some(ref p) = password {
                    fields.push(VaultFieldPayload { key: "password".into(), label: "Password".into(), value: p.clone(), secret: true });
                }
                if let Some(ref n) = notes {
                    fields.push(VaultFieldPayload { key: "notes".into(), label: "Notes".into(), value: n.clone(), secret: true });
                }
                Ok(Request::VaultImport { tree_id, title, category, url, username, source_op_ref: None, fields })
            }
            Some("rm") => Ok(Request::VaultRemove { tree_id: a(2).ok_or("missing TREE")?.into(), item_id: a(3).ok_or("missing ITEM_ID")?.into() }),
            Some("grant") => {
                let tree_id = a(2).ok_or("missing TREE")?.to_owned();
                let item_id = a(3).ok_or("missing ITEM_ID")?.to_owned();
                // (Every word after the item read, each an option it has: a word passed over
                // was a share wider than asked, `--ttl=30m --fields=password` one of every
                // field until revoked.)
                let options = options_of(&args[4..], &["--to", "--ttl-secs", "--ttl", "--fields", "--note", "--sock"], &["--toml", "--full"])?;
                let given = |name: &str| options.get(name).cloned();
                let grantee_handle = given("--to").ok_or("missing --to SUBAGENT")?;
                // (A time or fields given that can't be read is an error, not none: "30min" was
                // a share until revoked, and "--fields ," every field.)
                let ttl_secs = match (given("--ttl-secs"), given("--ttl")) {
                    (Some(s), _) => Some(s.trim().parse::<u64>().ok().filter(|n| *n > 0).ok_or_else(|| format!("--ttl-secs {s}: a whole number of seconds, more than 0"))?),
                    (None, Some(s)) => Some(parse_ttl_secs(&s).filter(|n| *n > 0).ok_or_else(|| format!("--ttl {s}: a time such as 30m, 2h or 90s"))?),
                    (None, None) => None,
                };
                let allowed_fields: Vec<String> = match given("--fields") {
                    Some(s) => {
                        let named: Vec<String> = s.split(',').map(|x| x.trim().to_owned()).filter(|x| !x.is_empty()).collect();
                        if named.is_empty() {
                            return Err(format!("--fields {s:?}: name the fields to share, apart by commas"));
                        }
                        named
                    }
                    None => Vec::new(),
                };
                let note = given("--note");
                Ok(Request::VaultGrant { tree_id, item_id, grantee_handle, ttl_secs, allowed_fields, note, grantee_agent_id: None })
            }
            Some("revoke") => Ok(Request::VaultRevoke { tree_id: a(2).ok_or("missing TREE")?.into(), grant_id: a(3).ok_or("missing GRANT_ID")?.into() }),
            Some("get") => Ok(Request::VaultRead {
                tree_id: a(2).ok_or("missing TREE")?.into(),
                item_id: a(3).ok_or("missing ITEM_ID")?.into(),
                field: flag_val(args, "--field"),
                screen_id: flag_val(args, "--screen"),
                screen_token: std::env::var("OLO_ARMADA_SCREEN_TOKEN").ok().filter(|s| !s.is_empty()),
            }),
            _ => Err("usage: oa vault list|import|add|rm|grant|revoke|get".into()),
        },
        Some("agy") => match a(1) {
            Some("status") => Ok(Request::AgyAuthStatus),
            Some("login") => match a(2) {
                Some("start") | None => Ok(Request::AgyLoginStart),
                Some("poll") => Ok(Request::AgyLoginPoll { login_id: a(3).ok_or("missing LOGIN_ID")?.into() }),
                Some("code") => Ok(Request::AgyLoginSubmitCode { login_id: a(3).ok_or("missing LOGIN_ID")?.into(), code: a(4).ok_or("missing CODE")?.into() }),
                Some("cancel") => Ok(Request::AgyLoginCancel { login_id: a(3).ok_or("missing LOGIN_ID")?.into() }),
                _ => Err("usage: oa agy login [start|poll ID|code ID CODE|cancel ID]".into()),
            },
            _ => Err("usage: oa agy status|login".into()),
        },
        Some("provider") => match a(1) {
            Some("list") => Ok(Request::ProviderList),
            Some("pool") => {
                let cli = a(2).and_then(CliKind::parse).ok_or("missing provider (claude|codex|pi)")?;
                let enabled = a(3).and_then(parse_on_off).ok_or("expected on|off")?;
                Ok(Request::ProviderSetPoolEnabled { cli, enabled })
            }
            Some("login") => {
                let cli = a(2).and_then(CliKind::parse).ok_or("missing provider (claude|codex|agy)")?;
                Ok(Request::ProviderLoginStart { cli })
            }
            _ => Err("usage: oa provider list|pool <CLI> on|off|login <CLI>".into()),
        },
        _ => Err(format!("unknown command `{}` (run `oa --help`)", args[0])),
    }
}

/// How long ago `at_ms` was, as a reminder's line says it.
fn ago(at_ms: i64) -> String {
    match now_ms().saturating_sub(at_ms).max(0) / 1000 {
        s if s < 60 => "just now".to_owned(),
        s if s < 3600 => format!("{} min ago", s / 60),
        s if s < 86_400 => format!("{} h ago", s / 3600),
        s => format!("{} d ago", s / 86_400),
    }
}

fn flag_val(args: &[String], flag: &str) -> Option<String> {
    args.windows(2).find(|w| w[0] == flag).map(|w| w[1].clone())
}

/// The options in `words`, every one read: each of `valued` once, its value after it or
/// after `=` (`--ttl=30m`), and each of `bare`; any other word, an option given twice, or one
/// with no value (the last word, or another option after it) is an error. (Read as not
/// given, a share's `--ttl` at the end was a share till revoked, and its `--fields` every
/// field.)
fn options_of(words: &[String], valued: &[&str], bare: &[&str]) -> Result<std::collections::BTreeMap<String, String>, String> {
    let mut out = std::collections::BTreeMap::new();
    let mut words = words.iter();
    while let Some(word) = words.next() {
        let (name, value) = match word.split_once('=') {
            Some((name, value)) if name.starts_with("--") => (name, Some(value.to_owned())),
            _ => (word.as_str(), None),
        };
        let value = if bare.contains(&name) && value.is_none() {
            String::new()
        } else if valued.contains(&name) {
            match value {
                Some(value) => value,
                None => match words.next() {
                    Some(value) if !value.starts_with("--") => value.clone(),
                    _ => return Err(format!("{name} needs a value")),
                },
            }
        } else {
            return Err(format!("`{word}` isn’t one of this command’s options ({})", valued.join(", ")));
        };
        if out.insert(name.to_owned(), value).is_some() {
            return Err(format!("{name} is given twice"));
        }
    }
    Ok(out)
}

fn print_human(data: &ResponseData, prefer_toml: bool, show_full: bool) {
    match data {
        ResponseData::Ok => println!("ok"),
        ResponseData::DaemonStatus(st) => {
            let hb_age_ms = if st.monitor_heartbeat_ms > 0 { now_ms().saturating_sub(st.monitor_heartbeat_ms) } else { -1 };
            // (Asleep with no agent alive to watch: its heartbeat is as old as that, and
            // said so, not as a number that reads like a watch that stopped.)
            let monitor = if st.monitor_at_rest { "monitor at rest".to_owned() } else { format!("monitor_hb={hb_age_ms}ms ago") };
            println!("olo-armadad {} (pid {}, user {}, uptime {}s, {monitor})", st.version, st.pid, st.user, st.uptime_secs);
            println!("  trees: {}, live agents: {}, connected users: {}", st.trees, st.live_agents, st.connected_users);
            if let Some(until) = st.upgrade_hold_until
                && until > now_ms()
            {
                println!("  upgrade hold active until {} ({})", until, st.upgrade_hold_reason.as_deref().unwrap_or("unspecified"));
            }
        }
        ResponseData::WhoAmI { agent, is_fork, read_only } => match agent {
            Some(a) => {
                println!("{}/{} ({}, state={}{}{})", a.tree_id, a.handle, a.cli.as_str(), a.state.short_label(), if *is_fork { ", FORK" } else { "" }, if *read_only { ", READ-ONLY" } else { "" })
            }
            None => println!("not bound to a managed agent session"),
        },
        ResponseData::Trees(trees) => {
            for t in trees {
                println!("{:<18} {:<22} live={}/{} attention={} root={}", t.tree_id, t.name, t.live_agents, t.total_agents, t.attention_count, t.root_cwd);
            }
        }
        ResponseData::TreeManifest(m) => {
            if prefer_toml {
                println!("{}", toml::to_string_pretty(m).unwrap_or_default());
            } else {
                println!("{}", serde_json::to_string_pretty(m).unwrap_or_default());
            }
        }
        ResponseData::Agents(list) => {
            for a in list {
                let mut badges = String::new();
                if a.lineage.is_fork {
                    badges.push_str(" [FORK RO]");
                }
                if a.full_permissions {
                    badges.push_str(" [FULL]");
                }
                if a.auto_approve {
                    badges.push_str(" [AUTO]");
                }
                if a.keep_going {
                    badges.push_str(" [KEEP]");
                }
                let eff = a.effort.map(|e| e.as_str()).unwrap_or("-");
                let rss_mb = a.resources.rss_bytes / (1024 * 1024);
                let note = a.status_note.as_deref().unwrap_or("");
                println!(
                    "{:<18} {:<6} {:<10} eff={:<6} cpu={:4.0}% rss={:4}M ctx={:4.0}% wait={:<18}{}{}",
                    a.handle,
                    a.cli.as_str(),
                    a.state.short_label(),
                    eff,
                    a.resources.cpu_pct,
                    rss_mb,
                    a.usage.context_pct,
                    a.wait_state.display(),
                    badges,
                    if note.is_empty() { String::new() } else { format!(" — {note}") }
                );
            }
        }
        ResponseData::Agent(a) => println!("{} [{}] state={}", a.handle, a.cli.as_str(), a.state.short_label()),
        ResponseData::ReadOutput { text, .. } => println!("{text}"),
        ResponseData::Receipts(rs) => {
            for r in rs {
                println!("{:<18} {:?} ({}){}", r.handle, r.status, r.msg_id, if r.as_command { " given as its own command" } else { "" });
            }
        }
        ResponseData::Inbox(items) => {
            for it in items {
                println!("{} {} {}", if it.pinned { "[REMINDER]" } else { "          " }, it.id, it.body);
                if it.pinned {
                    let given = it.last_given_at.map_or_else(|| "never given again".to_owned(), |at| format!("last given {}", ago(at)));
                    println!("           set by {} {} · {given}", olo_armada_proto::said_by(&it.envelope), ago(it.edited_at.unwrap_or(it.created_at)));
                }
            }
        }
        ResponseData::Reminder { item, given } => {
            println!("reminder {} for {}: {}", item.id, item.agent_handle, item.body.lines().next().unwrap_or(""));
            if let Some(r) = given {
                println!("given: {:?}", r.status);
            }
        }
        ResponseData::Verb(v) => println!("supported={} applied={} — {}", v.supported, v.applied, v.message),
        ResponseData::Events { cursor, standing_boxes, waiting_for_lead, events } => {
            println!("cursor={cursor} standing_boxes={} waiting_for_lead={} events={}", standing_boxes.len(), waiting_for_lead.len(), events.len());
            for b in standing_boxes {
                println!("  [STANDING BOX] {} -> {}", b.handle, b.state.short_label());
            }
            let now = now_ms();
            for w in waiting_for_lead {
                let age_min = now.saturating_sub(w.updated_at).max(0) / 60_000;
                println!("  [WAITING FOR LEAD] {} (idle {}m)", w.handle, age_min);
            }
            for ev in events {
                println!("  #{} [{:?}] {} — {}", ev.seq, ev.kind, ev.handle.as_deref().unwrap_or("-"), ev.summary);
                if let Some(ref msg) = ev.last_message
                    && !msg.trim().is_empty()
                {
                    let display = if show_full || msg.chars().count() <= 300 { msg.clone() } else { format!("{}…", msg.chars().take(299).collect::<String>()) };
                    for line in display.lines() {
                        println!("      | {line}");
                    }
                }
            }
        }
        ResponseData::Job(j) => println!("job {} [{}] {:?} exit={}", j.job_id, j.name, j.status, j.exit_code.map_or_else(|| "-".to_owned(), |c| c.to_string())),
        ResponseData::Jobs(jobs) => {
            for j in jobs {
                println!(
                    "{} {:<18} {:<9} lock={} slot={} exit={}",
                    j.job_id,
                    j.name,
                    format!("{:?}", j.status),
                    j.lock_name.as_deref().unwrap_or("-"),
                    j.slot_name.as_deref().unwrap_or("-"),
                    j.exit_code.map_or_else(|| "-".to_owned(), |c| c.to_string())
                );
            }
        }
        ResponseData::Slots(slots) => {
            for s in slots {
                println!("{:<16} held={}/{} queued={}", s.name, s.held_by.len(), s.capacity, s.queued.len());
            }
        }
        ResponseData::Deliveries(items) => {
            if items.is_empty() {
                println!("nothing sent (an agent sends a file to the person with: oa file send PATH --note TEXT)");
            }
            for d in items {
                let note = if d.note.is_empty() { String::new() } else { format!(" — {}", d.note.lines().next().unwrap_or_default()) };
                println!("{}  {:<28} {:>10}  from {}{note}", d.item_id, d.name, olo_armada_proto::files::size_said(d.size), d.from_handle);
            }
        }
        ResponseData::Pasted { files, retention_days } => {
            if files.is_empty() {
                println!("nothing pasted (a person pastes or drops files on an agent's terminal in Olo Agent Armada)");
            }
            let now = olo_armada_proto::now_ms();
            for p in files {
                let mins = (now - p.at_ms).max(0) / 60_000;
                let ago = match mins {
                    0 => "just now".to_owned(),
                    1..=59 => format!("{mins} min ago"),
                    60..=2879 => format!("{} h ago", mins / 60),
                    _ => format!("{} days ago", mins / 1440),
                };
                println!("{:<40} {:>10}  {ago}", p.name, olo_armada_proto::files::size_said(p.size));
            }
            if !files.is_empty() {
                match *retention_days {
                    0 => println!("Kept till a person removes them (the tree's retention_days is 0)."),
                    days => println!("Each goes once it is {days} days old (the tree's retention_days): copy what is needed longer than that."),
                }
            }
        }
        ResponseData::Pins(pins) => {
            if pins.is_empty() {
                println!("no pins (make one with: oa pin set TREE NAME --view JSON --data JSON)");
            }
            for pin in pins {
                println!("{:<20} {:<28} owner={}", pin.name, pin.title, pin.owner);
            }
        }
        ResponseData::Board(entries) => {
            for e in entries {
                println!("[{:<19}] {} (by {}) [{}]", e.section.label(), e.text, e.updated_by, e.id);
            }
        }
        ResponseData::PoolStatus(p) => {
            println!("Token Pool: running={} addr={} req/hr={} tokens/day={}", p.running, p.listen_addr, p.total_requests_hour, p.total_tokens_today);
            for a in &p.accounts {
                println!(
                    "  {:<12} {:<10} {:<18} enabled={} status={} quota={}",
                    a.id,
                    a.provider,
                    a.label,
                    a.enabled,
                    a.status,
                    a.quota_remaining_pct.map_or_else(|| "-".to_owned(), |q| format!("{q:.0}%"))
                );
            }
        }
        ResponseData::Screens(screens) => {
            for s in screens {
                println!("{:<14} {:<18} {}x{} running={} agent={}", s.screen_id, s.name, s.width, s.height, s.running, s.assigned_agent.as_deref().unwrap_or("-"));
            }
        }
        ResponseData::Screen(s) => println!("screen {} ({}) {}x{} running={}", s.screen_id, s.name, s.width, s.height, s.running),
        // (Where it went, once: "secret injected into filltest (the focused field of
        // filltest)" named the screen twice.)
        ResponseData::ScreenSecretPasted { screen_id, pasted_into } => {
            if pasted_into.contains(screen_id.as_str()) {
                println!("typed into {pasted_into}");
            } else {
                println!("typed into {pasted_into} of {screen_id}");
            }
        }
        ResponseData::AgyAuthStatus(st) => {
            if st.signed_in {
                println!("Antigravity: signed in as {} (method={}, direct — outside Token Pool)", st.email.as_deref().unwrap_or("authenticated"), st.auth_method.as_deref().unwrap_or("oauth"));
            } else {
                println!("Antigravity: not signed in ({})", st.detail.as_deref().unwrap_or("run `oa agy login`"));
            }
        }
        ResponseData::Providers(list) => {
            for p in list {
                let mode = if !p.supports_pool {
                    "direct (no pool)"
                } else if p.use_token_pool {
                    "token pool"
                } else {
                    "direct"
                };
                let acct = if p.use_token_pool {
                    "-".to_owned()
                } else if p.direct_signed_in {
                    p.direct_email.clone().unwrap_or_else(|| "signed in".into())
                } else {
                    "not signed in".into()
                };
                println!("{:<12} {:<18} cli={} account={}", p.display_name, mode, if p.cli_available { "ok" } else { "missing" }, acct);
            }
        }
        ResponseData::AgyLoginSession(s) => {
            println!("provider login {} [{:?}]", s.login_id, s.state);
            if let Some(ref url) = s.auth_url {
                println!("  url: {url}");
            }
            if let Some(ref dc) = s.device_code {
                println!("  code: {dc}");
            }
            if let Some(ref email) = s.email {
                println!("  account: {email}");
            }
            if let Some(ref detail) = s.detail {
                println!("  {detail}");
            }
            if let Some(ref err) = s.error {
                println!("  error: {err}");
            }
        }
        ResponseData::VaultSnapshot(v) => {
            let scope = v.scope_agent.as_deref().unwrap_or(&v.owner_handle);
            println!("Vault [{}/{}] — {} item(s), {} active subagent grant(s)", v.tree_id, scope, v.items.len(), v.grants.len());
            for it in &v.items {
                println!("  {:<12} {:<24} user={:<22} fields=[{}] grants={}", it.item_id, it.title, it.username.as_deref().unwrap_or("-"), it.field_keys.join(","), it.active_grants);
            }
            for g in &v.grants {
                let ttl = match g.expires_at {
                    Some(exp) => format!("{}m left", ((exp - now_ms()).max(0)) / 60_000),
                    None => "until revoked".into(),
                };
                let scr = if g.synced_screens.is_empty() { String::new() } else { format!(" screens=[{}]", g.synced_screens.join(",")) };
                println!("  [GRANT {}] {} -> {} ({}){}", g.grant_id, g.item_title, g.grantee_handle, ttl, scr);
            }
        }
        ResponseData::VaultItem(it) => println!("vault item {} ({}) fields=[{}]", it.item_id, it.title, it.field_keys.join(",")),
        ResponseData::VaultGrant(g) => {
            println!("grant {} shared `{}` -> {} (screens: {})", g.grant_id, g.item_title, g.grantee_handle, if g.synced_screens.is_empty() { "none".to_owned() } else { g.synced_screens.join(", ") })
        }
        ResponseData::VaultSecret(s) => println!("{}", s.value),
        ResponseData::VaultItemDetail(d) => println!("{}", serde_json::to_string_pretty(d).unwrap_or_default()),
        other => println!("{}", serde_json::to_string_pretty(other).unwrap_or_default()),
    }
}

fn parse_ttl_secs(raw: &str) -> Option<u64> {
    let s = raw.trim().to_ascii_lowercase();
    if let Some(d) = s.strip_suffix('d') {
        d.parse::<u64>().ok()?.checked_mul(86_400)
    } else if let Some(m) = s.strip_suffix('m') {
        m.parse::<u64>().ok()?.checked_mul(60)
    } else if let Some(h) = s.strip_suffix('h') {
        h.parse::<u64>().ok()?.checked_mul(3600)
    } else if let Some(sec) = s.strip_suffix('s') {
        sec.parse::<u64>().ok()
    } else {
        s.parse::<u64>().ok()
    }
}

/// Run a command in the caller's own process while holding a counted daemon resource slot
/// (`oa slot exec NAME [--timeout S] -- CMD...`), always releasing the slot on exit.
fn run_slot_exec(args: &[String]) -> i32 {
    let Some(slot_name) = args.first().cloned() else {
        eprintln!("usage: oa slot exec NAME [--timeout S] -- CMD...");
        return 2;
    };
    let Some(pos) = args.iter().position(|x| x == "--") else {
        eprintln!("usage: oa slot exec NAME [--timeout S] -- CMD...");
        return 2;
    };
    let cmd = &args[pos + 1..];
    if cmd.is_empty() {
        eprintln!("error: missing command after `--`");
        return 2;
    }
    let timeout_secs = flag_val(&args[..pos], "--timeout").and_then(|s| s.parse().ok()).unwrap_or(3600);
    let sock = default_socket_path();
    let holder = format!("{}:{}", std::env::var(ENV_AGENT).unwrap_or_else(|_| "cli".into()), std::process::id());
    let caller = CallerContext { pid: Some(std::process::id()), ..Default::default() };
    match unix_rpc(&sock, &RpcEnvelope { id: 1, caller: caller.clone(), request: Request::SlotAcquire { name: slot_name.clone(), holder: holder.clone(), timeout_secs } }) {
        Ok(r) if r.ok => {}
        Ok(r) => {
            eprintln!("error acquiring slot `{slot_name}`: {}", r.error.unwrap_or_else(|| "denied".into()));
            return 1;
        }
        Err(e) => {
            eprintln!("error: {e}");
            return 1;
        }
    }
    let status = std::process::Command::new(&cmd[0]).args(&cmd[1..]).status();
    let _ = unix_rpc(&sock, &RpcEnvelope { id: 2, caller, request: Request::SlotRelease { name: slot_name, holder } });
    match status {
        Ok(st) => st.code().unwrap_or(1),
        Err(e) => {
            eprintln!("error running `{}`: {e}", cmd[0]);
            127
        }
    }
}

fn parse_on_off(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "on" | "true" | "1" | "yes" | "enable" => Some(true),
        "off" | "false" | "0" | "no" | "disable" => Some(false),
        _ => None,
    }
}

fn run_interactive_provider_login(cli: CliKind) -> i32 {
    use std::io::{self, Write};
    let sock = default_socket_path();
    let uid = unsafe { libc::getuid() };
    let handle = std::env::var("USER").unwrap_or_else(|_| format!("uid-{uid}"));
    let caller = CallerContext {
        user: Some(UserIdentity { handle: handle.clone(), email: String::new(), display_name: handle, auth_level: AuthLevel::LocalPeer { uid } }),
        harness_session_id: None,
        agent_hint: None,
        tree_hint: None,
        pid: Some(std::process::id()),
        peer_pid: None,
        peer_uid: None,
        verified_from_socket: false,
        screen_token: None,
        principal: Default::default(),
        hello_before: None,
    };
    let rpc = |id: u64, request: Request| unix_rpc(&sock, &RpcEnvelope { id, caller: caller.clone(), request });

    let mut sess = match rpc(1, Request::ProviderLoginStart { cli }) {
        Ok(r) if r.ok => match r.data {
            Some(ResponseData::AgyLoginSession(s)) => s,
            _ => {
                eprintln!("error: unexpected response from olo-armadad");
                return 1;
            }
        },
        Ok(r) => {
            eprintln!("error: {}", r.error.unwrap_or_else(|| "failed to start sign-in".into()));
            return 1;
        }
        Err(e) => {
            eprintln!("error: {e}");
            return 1;
        }
    };

    let mut seq = 2u64;
    for _ in 0..40 {
        if sess.auth_url.is_some() || matches!(sess.state, AgyLoginState::Completed | AgyLoginState::Failed | AgyLoginState::Cancelled) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
        if let Ok(r) = rpc(seq, Request::AgyLoginPoll { login_id: sess.login_id.clone() })
            && let Some(ResponseData::AgyLoginSession(s)) = r.data
        {
            sess = s;
        }
        seq += 1;
    }

    let Some(ref url) = sess.auth_url else {
        eprintln!("error: {}", sess.error.unwrap_or_else(|| "did not receive OAuth URL".into()));
        return 1;
    };

    println!("\nOpen this URL in your browser to sign in to {}:\n\n  {url}\n", cli.as_str());
    if let Some(ref dc) = sess.device_code {
        println!("Enter this one-time code in your browser:  {dc}\nWaiting for approval…");
        for _ in 0..240 {
            if matches!(sess.state, AgyLoginState::Completed | AgyLoginState::Failed | AgyLoginState::Cancelled) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_secs(1));
            seq += 1;
            if let Ok(pr) = rpc(seq, Request::AgyLoginPoll { login_id: sess.login_id.clone() })
                && let Some(ResponseData::AgyLoginSession(next)) = pr.data
            {
                sess = next;
            }
        }
        if sess.state == AgyLoginState::Completed {
            println!("Signed in as {} (live {} agents restarting seamlessly with verified resume).", sess.email.as_deref().unwrap_or("authenticated"), cli.as_str());
            return 0;
        }
        eprintln!("error: {}", sess.error.or(sess.detail).unwrap_or_else(|| "sign-in failed".into()));
        return 1;
    }

    print!("Paste the authorization code and press Enter (empty to cancel): ");
    let _ = io::stdout().flush();
    let mut code = String::new();
    if io::stdin().read_line(&mut code).is_err() || code.trim().is_empty() {
        let _ = rpc(seq, Request::AgyLoginCancel { login_id: sess.login_id });
        println!("Cancelled. Existing account unchanged.");
        return 1;
    }

    match rpc(seq, Request::AgyLoginSubmitCode { login_id: sess.login_id.clone(), code: code.trim().to_owned() }) {
        Ok(r) if r.ok => {
            if let Some(ResponseData::AgyLoginSession(mut s)) = r.data {
                for _ in 0..60 {
                    if matches!(s.state, AgyLoginState::Completed | AgyLoginState::Failed | AgyLoginState::Cancelled) {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(250));
                    seq += 1;
                    if let Ok(pr) = rpc(seq, Request::AgyLoginPoll { login_id: s.login_id.clone() })
                        && let Some(ResponseData::AgyLoginSession(next)) = pr.data
                    {
                        s = next;
                    }
                }
                if s.state == AgyLoginState::Completed {
                    println!("Signed in as {} (live {} agents restarting seamlessly with verified resume).", s.email.as_deref().unwrap_or("authenticated"), cli.as_str());
                    return 0;
                }
                eprintln!("error: {}", s.error.or(s.detail).unwrap_or_else(|| "sign-in failed".into()));
                return 1;
            }
            1
        }
        Ok(r) => {
            eprintln!("error: {}", r.error.unwrap_or_else(|| "code submission failed".into()));
            1
        }
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A reminder's words and `--now` are read in either order: "--now" before the words
    /// was "missing TEXT", and a word it doesn't know, two TEXTs or a TEXT beside `--file`
    /// are refused, not taken for some of them.
    #[test]
    fn a_reminders_words_and_now_come_in_either_order() {
        let add = |rest: &[&str]| {
            let args: Vec<String> = ["reminder", "add", "website", "b-1"].iter().chain(rest).map(|s| (*s).to_owned()).collect();
            parse_request(&args)
        };
        for rest in [&["Keep the README current.", "--now"][..], &["--now", "Keep the README current."]] {
            match add(rest) {
                Ok(Request::ReminderAdd { text, give_now, .. }) => assert_eq!((text.as_str(), give_now), ("Keep the README current.", true), "{rest:?}"),
                other => panic!("{rest:?}: {other:?}"),
            }
        }
        match add(&["Keep the README current."]) {
            Ok(Request::ReminderAdd { give_now, .. }) => assert!(!give_now),
            other => panic!("{other:?}"),
        }
        for rest in [&["--now"][..], &["--nwo", "Keep it."], &["Keep", "it."], &["Keep it.", "--file", "/var/tmp/x"], &["--file"]] {
            assert!(add(rest).is_err(), "{rest:?} was taken");
        }
        // (Words that begin "--" are refused, and the refusal says how they're given.)
        let said = add(&["--words that begin so"]).expect_err("taken for words or an option");
        assert!(said.contains("--file PATH"), "{said}");
        let edit: Vec<String> = ["reminder", "edit", "website", "b-1", "item-1", "--now", "New words."].iter().map(|s| (*s).to_owned()).collect();
        assert!(parse_request(&edit).is_err(), "an edit took --now, which it can't do");
    }

    /// A share's time or fields that `oa` can't read are refused, not taken for none: "30min"
    /// was a share till revoked, its key signing on after the half hour, and "--fields ,"
    /// every field of the item; so too `--ttl` or `--fields` with no value after it, a word it
    /// doesn't know, or one given twice. `--ttl=30m` is read as `--ttl 30m` (passed over, it
    /// was a share of every field until revoked).
    #[test]
    fn a_share_oa_cant_read_is_refused() {
        let grant = |extra: &[&str]| {
            let mut args: Vec<String> = ["vault", "grant", "website", "item-1", "--to", "b-1"].iter().map(|s| (*s).to_owned()).collect();
            args.extend(extra.iter().map(|s| (*s).to_owned()));
            parse_request(&args)
        };
        let unreadable = [
            &["--ttl", "30min"][..],
            &["--ttl", "0"],
            &["--ttl-secs", "soon"],
            &["--fields", ","],
            &["--ttl"],
            &["--fields"],
            &["--fields", "--ttl", "2h"],
            &["--feilds", "password"],
            &["--ttl", "2h", "--ttl", "4h"],
            &["password"],
        ];
        for unread in unreadable {
            assert!(grant(unread).is_err(), "{unread:?} was taken");
        }
        for (asked, how) in [(&["--ttl", "2h", "--fields", "password"][..], "apart"), (&["--ttl=2h", "--fields=password"], "with =")] {
            match grant(asked) {
                Ok(Request::VaultGrant { ttl_secs, allowed_fields, .. }) => assert_eq!((ttl_secs, allowed_fields), (Some(7200), vec!["password".to_owned()]), "{how}"),
                other => panic!("{how}: {other:?}"),
            }
        }
    }
}
