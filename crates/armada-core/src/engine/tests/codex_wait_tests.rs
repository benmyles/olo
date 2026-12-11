use super::*;
use olo_armada_proto::KeptBecause;
use std::io::Write as _;

const HANG_GUARD_SECS: u64 = 75;
const SNAPSHOT: &str = include_str!("../../../../agent-screen/tests/fixtures/codex-0.177.1-faster-model.snap");
const LIMIT: &str = include_str!("../../../../agent-screen/tests/fixtures/codex-0.174.0-rate-limit-switch.txt");
const PROMPT: &str = include_str!("../../../../agent-screen/tests/fixtures/codex-0.174.0-at-prompt.txt");
const CLAUDE_PROMPT: &str = include_str!("../../../../agent-screen/tests/fixtures/claude-2.1.339-at-work-under-a-draft.txt");
const REMAP_ACCEPT: &str = "[tui.keymap.list]\naccept = [\"2\"]\n";
const FAKE_CODEX: &str = r#"#!/usr/bin/python3
import os, select, sys, tty
from pathlib import Path

if "--version" in sys.argv:
    print("codex-cli 0.177.1")
    sys.exit(0)
assert Path(os.environ["HOME"]).resolve() == Path.cwd().parent / "home"
assert Path(os.environ["CODEX_HOME"]).resolve() == Path.cwd().parent / "codex"
tty.setraw(0)
mode = "prompt"
draft = bytearray()
keys = Path("keys").open("ab", buffering=0)

def draw(screen, cursor=""):
    os.write(1, ("\x1b[2J\x1b[H" + "\r\n".join(screen.splitlines()) + cursor).encode())

def prompt():
    if draft:
        draw("─" * 50 + "\n› " + draft.decode("ascii") + "\n" + "─" * 50 +
             "\n  GPT-5.5 default · /made-up/work", "\x1b[2;%dH" % (3 + len(draft)))
    else:
        draw(Path("prompt").read_text())
    Path("composer").write_bytes(draft)

prompt()
while True:
    if Path("next").exists():
        command = Path("next").read_text()
        Path("next").unlink()
        if command == "barrier":
            while select.select([0], [], [], 0)[0]:
                keys.write(os.read(0, 4096))
            Path("barrier").touch()
            continue
        mode = command
        if mode == "quit":
            sys.exit(0)
        if mode == "prompt":
            prompt()
        elif mode == "drawing":
            draw(Path("menu").read_text().split("No action is required.")[0])
        else:
            draw(Path("menu").read_text())
    if not select.select([0], [], [], .01)[0]:
        continue
    if mode == "race":
        # Codex has a response ready before its input handler takes the key.
        mode = "prompt"
        prompt()
    elif mode == "race-held":
        mode = "hold-draft"
    key = os.read(0, 1 if mode == "prompt" and not draft else 4096)
    if not key:
        sys.exit(0)
    keys.write(key)
    if mode == "hold-draft":
        if key == b"2":
            draft.extend(key)
        continue
    if mode != "prompt":
        continue
    if key == b"\x7f":
        del draft[-1:]
        prompt()
    elif key == b"2" and not draft:
        draft.extend(key)
        prompt()
    elif b"\r" in key:
        draft.clear()
        prompt()
"#;

struct CodexWaitPty {
    eng: Arc<ArmadaEngine>,
    dir: TestDir,
}

impl CodexWaitPty {
    fn new(cli: CliKind, auto_approve: bool, menu: &str, custom_keys: bool) -> Self {
        let id = new_id();
        let dir = TestDir(std::env::temp_dir().join(format!("ow{}", &id[id.len() - 6..])));
        let work = dir.join("work");
        let home = dir.join("home");
        let run = dir.join("run");
        std::os::unix::fs::DirBuilderExt::mode(std::fs::DirBuilder::new().recursive(true), 0o700).create(&run).unwrap();
        std::fs::create_dir_all(&work).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        let prompt = if cli == CliKind::Claude { CLAUDE_PROMPT.lines().skip(4).collect::<Vec<_>>().join("\n").replace("half typed words, theirs", "") } else { PROMPT.trim().into() };
        std::fs::write(work.join("prompt"), prompt).unwrap();
        std::fs::write(work.join("menu"), menu).unwrap();
        let eng = ArmadaEngine::open_in(dir.join("state"), dir.join("daemon"), home, "dana".into(), run).unwrap();
        eng.db.upsert_tree(&serde_json::from_value(serde_json::json!({"tree_id": "site", "name": "Site", "root_cwd": work})).unwrap()).unwrap();
        let fake = write_fake_script(&work, "fake", FAKE_CODEX);
        eng.agy_auth.override_cli(cli, fake);
        let mut manifest = AgentManifest::minimal("site", "builder", cli, work.to_string_lossy());
        manifest.policy.allow_token_pool = false;
        manifest.policy.auto_approve = auto_approve;
        let codex_home = dir.join("codex");
        std::fs::create_dir_all(&codex_home).unwrap();
        if custom_keys {
            std::fs::write(codex_home.join("config.toml"), REMAP_ACCEPT).unwrap();
        }
        manifest.env.insert("CODEX_HOME".into(), codex_home.to_string_lossy().into_owned());
        let rig = Self { eng, dir };
        let reply = ask(&rig.eng, &CallerContext::operator(), Request::AgentUpsert { manifest, start_now: true });
        assert!(reply.ok, "{:?}", reply.error);
        rig
    }

    fn draw(&self, mode: &str) {
        // Publish a whole command to the foreground program.
        let work = self.dir.join("work");
        let mut file = std::fs::File::create(work.join("command")).unwrap();
        file.write_all(mode.as_bytes()).unwrap();
        std::fs::rename(work.join("command"), work.join("next")).unwrap();
    }

    fn state(&self) -> AgentState {
        self.eng.db.get_agent("site", "builder").unwrap().state
    }

    fn count(&self) -> u64 {
        let reply = ask(&self.eng, &CallerContext::operator(), Request::AgentList { tree_id: Some("site".into()), tag: None, include_screens: false });
        let Some(ResponseData::Agents(agents)) = reply.data else { panic!("expected the agent: {:?}", reply.error) };
        agents[0].codex_wait_menu_dismissals
    }

    fn keys(&self) -> Vec<u8> {
        std::fs::read(self.dir.join("work/keys")).unwrap_or_default()
    }

    fn all_queued_bytes(&self) -> Vec<u8> {
        self.draw("barrier");
        until("the foreground program acknowledged all queued bytes", HANG_GUARD_SECS, &|| self.dir.join("work/barrier").exists());
        self.keys()
    }

    fn visible(&self, expected: impl Fn(&str) -> bool) -> bool {
        self.eng.ptys.get("site", "builder").is_some_and(|pty| expected(&pty.active_bottom_text(u16::MAX)))
    }

    fn send(&self, text: &str) -> SendReceipt {
        let reply = ask(
            &self.eng,
            &person("dana"),
            Request::Send {
                selector: TargetSelector { tree_id: "site".into(), handles: vec!["builder".into()], ..Default::default() },
                envelope: from_lead(),
                text: text.into(),
                pin: false,
                place: None,
                about: None,
                files: Vec::new(),
            },
        );
        let Some(ResponseData::Receipts(mut receipts)) = reply.data else { panic!("expected a receipt: {:?}", reply.error) };
        receipts.remove(0)
    }
}

impl Drop for CodexWaitPty {
    fn drop(&mut self) {
        let _ = ask(&self.eng, &CallerContext::operator(), Request::AgentStop { tree_id: "site".into(), handle: "builder".into(), tree_subtree: false });
    }
}

fn faster_model_snapshot() -> &'static str {
    SNAPSHOT.split_once("\n---\n").unwrap().1
}

#[test]
fn codex_faster_model_keeps_messages_until_the_picker_closes() {
    for auto_approve in [false, true] {
        let rig = CodexWaitPty::new(CliKind::Codex, auto_approve, faster_model_snapshot(), false);
        until("Codex at its composer", HANG_GUARD_SECS, &|| matches!(rig.state(), AgentState::Idle));
        rig.draw("drawing");
        until("the watcher saw the picker before its footer", HANG_GUARD_SECS, &|| matches!(rig.state(), AgentState::Working | AgentState::WaitingQuestion(_)));
        assert!(matches!(rig.state(), AgentState::Working));
        assert_eq!(rig.all_queued_bytes(), b"");
        rig.draw("menu");
        until("Codex read its shortcut", HANG_GUARD_SECS, &|| !rig.keys().is_empty() && matches!(rig.state(), AgentState::Working));
        assert_eq!(rig.keys(), b"2");
        assert!(matches!(rig.state(), AgentState::Working));
        let receipt = rig.send("Continue the report.");
        assert_eq!(receipt.kept_because, Some(KeptBecause::CodexWaitMenu));
        assert!(kept_ids(&rig.eng, "builder").contains(&receipt.msg_id));
        let queued = rig.eng.db.list_undelivered_inbox("site", "builder").unwrap();
        assert_eq!(queued[0].kept_because, Some(KeptBecause::CodexWaitMenu));
        assert_eq!(rig.keys(), b"2");

        rig.draw("prompt");
        until("the kept message reaches the composer", HANG_GUARD_SECS, &|| rig.keys().contains(&b'\r'));
        let keys = rig.keys();
        assert!(keys.starts_with(b"2") && keys.ends_with(b"\r"), "{keys:?}");
        assert_eq!(keys.iter().filter(|&&key| key == b'\r').count(), 1, "{keys:?}");
        assert!(String::from_utf8_lossy(&keys).contains("Continue the report."));
        assert!(!keys.contains(&0x1b));
        until("dismissal in the agent list", HANG_GUARD_SECS, &|| rig.count() == 1);
        rig.draw("menu");
        until("shortcut for the next picker", HANG_GUARD_SECS, &|| rig.keys().ends_with(b"\r2"));
        rig.draw("prompt");
        until("the second dismissal in the agent list", HANG_GUARD_SECS, &|| rig.count() == 2);
        for kind in [EventKind::QuestionNeeded, EventKind::ApprovalNeeded] {
            assert!(events_of(&rig.eng, kind).is_empty(), "{kind:?}");
        }
        let notices = events_of(&rig.eng, EventKind::DaemonNotice);
        assert!(notices.iter().all(|event| event.payload["conversation_unsure"] == true), "{notices:?}");
    }
}

#[test]
fn codex_faster_model_changed_words_get_no_key() {
    let changed = faster_model_snapshot().replace("handling", "solving");
    let rig = CodexWaitPty::new(CliKind::Codex, true, &changed, false);
    rig.draw("menu");
    until("changed menu left as a question", HANG_GUARD_SECS, &|| matches!(rig.state(), AgentState::WaitingQuestion(_)) || !rig.keys().is_empty());
    assert_eq!(rig.all_queued_bytes(), b"");
    assert_eq!(rig.count(), 0);
}

#[test]
fn codex_faster_model_usage_limit_remains_a_persons_choice() {
    let rig = CodexWaitPty::new(CliKind::Codex, true, LIMIT, false);
    rig.draw("menu");
    until("usage-limit choice reaches Activity", HANG_GUARD_SECS, &|| {
        events_of(&rig.eng, EventKind::QuestionNeeded).iter().any(|event| event.payload["dialog"] == "codex_rate_limit_switch") || !rig.keys().is_empty()
    });
    assert_eq!(rig.all_queued_bytes(), b"");
    assert_eq!(rig.count(), 0);
}

#[test]
fn codex_faster_model_menu_on_another_harness_gets_no_key() {
    let menu = format!("· Simmering… (0s · ↓ 23 tokens · thinking)\n\n{}", faster_model_snapshot());
    let rig = CodexWaitPty::new(CliKind::Claude, true, &menu, false);
    until("Claude at its own composer", HANG_GUARD_SECS, &|| matches!(rig.state(), AgentState::Idle));
    rig.draw("menu");
    until("the watcher read Claude's menu words", HANG_GUARD_SECS, &|| matches!(rig.state(), AgentState::WaitingQuestion(_) | AgentState::Working));
    assert_eq!(rig.all_queued_bytes(), b"");
    assert_eq!(rig.count(), 0);
}

#[test]
fn codex_faster_model_custom_keys_stay_with_the_person() {
    for custom_at_start in [true, false] {
        let rig = CodexWaitPty::new(CliKind::Codex, true, faster_model_snapshot(), custom_at_start);
        until("Codex at its composer", HANG_GUARD_SECS, &|| matches!(rig.state(), AgentState::Idle));
        if !custom_at_start {
            std::fs::write(rig.dir.join("codex/config.toml"), REMAP_ACCEPT).unwrap();
        }
        rig.draw("menu");
        until("the picker holds input with custom keys", HANG_GUARD_SECS, &|| matches!(rig.state(), AgentState::Working));
        assert_eq!(rig.send("Wait at this picker.").kept_because, Some(KeptBecause::CodexWaitMenu));
        assert_eq!(rig.all_queued_bytes(), b"");
    }
}

#[test]
fn codex_faster_model_one_stray_digit_is_erased_if_the_picker_closed() {
    let rig = CodexWaitPty::new(CliKind::Codex, true, faster_model_snapshot(), false);
    until("Codex at its empty composer", HANG_GUARD_SECS, &|| matches!(rig.state(), AgentState::Idle));
    rig.draw("race");
    until("the exact stray digit erased from the composer", HANG_GUARD_SECS, &|| rig.keys().len() >= 2 && rig.visible(|screen| screen.contains("Ask Codex to do anything")));
    assert_eq!(rig.keys(), b"2\x7f");
    let composer = std::fs::read(rig.dir.join("work/composer")).unwrap();
    assert!(composer.is_empty());
    println!("PTY bytes: {:02x?}, composer: {composer:?}", rig.keys());
    assert_eq!(rig.count(), 0);
}

#[test]
fn codex_faster_model_leaves_the_composer_after_a_persons_key() {
    let rig = CodexWaitPty::new(CliKind::Codex, false, faster_model_snapshot(), false);
    until("Codex at its empty composer", HANG_GUARD_SECS, &|| matches!(rig.state(), AgentState::Idle));
    rig.draw("race-held");
    until("Codex read its shortcut", HANG_GUARD_SECS, &|| rig.keys() == b"2");
    // Right at the end of a draft leaves its cells and cursor unchanged.
    let right = b"\x1b[C";
    let pressed = ask(
        &rig.eng,
        &person("dana"),
        Request::PtyInput { tree_id: "site".into(), handle: "builder".into(), bytes: right.to_vec(), writer: Some("test-writer".into()), seq: 1, typed: true, pty_id: None, keys: Vec::new() },
    );
    assert!(pressed.ok, "{:?}", pressed.error);
    until("Codex received Dana's key", HANG_GUARD_SECS, &|| rig.keys().len() > 1);
    rig.draw("prompt");
    until("watcher saw the composer with a draft", HANG_GUARD_SECS, &|| matches!(rig.state(), AgentState::Idle) && rig.visible(|screen| screen.contains("› 2")));
    assert_eq!(rig.keys(), b"2\x1b[C");
    assert_eq!(std::fs::read(rig.dir.join("work/composer")).unwrap(), b"2");
    assert_eq!(rig.count(), 0);
}
