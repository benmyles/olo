---
name: olo-agents
description: "Run Olo's native Rex subagent hierarchy through `olo agent` and `tools/dev/agents`: Lead (Claude Fable 5.2) -> Minder (Claude Fable 5.2 medium) -> Builders (Claude Opus 5.5 xhigh, auto-memory off, max 4 at once) & Second Investigator (agy-help: Claude Opus 5.5 xhigh), Code Reviewers (Codex Astra 6.2 xhigh + agy-review: Claude Opus 5.5 xhigh, max 2 rounds each), and Visual Design Reviewers (agy-look: Claude Opus 5.5 xhigh by the pixel, opus-look: Claude Opus 5.5 xhigh of the design, alongside the code reviewers whenever visual design work is involved). No helper is an Antigravity agy any more; the agy-* front doors keep their names. Use for parallel crate work, managing the minder, running code/visual reviews, and handling review escalations."
---


> **How we work now (Ben, 2026-11-29):** the lead does the work itself: no minder, no builders fanned out ("you can
> still use agents for review/prose/qa etc but no fanning out builders"). Use this skill for the reviewers, the looks,
> prose and QA helpers and the second investigator, each started by the lead itself. What it says of minders and
> builders is how the tooling works, kept for a day he asks for them again.

# Subagents: Lead ▸ Minder (Fable 5.2 `medium`) ▸ Builders (`Opus 5.5 xhigh`) & Reviewers

Every helper runs as a native Rex child tab through `olo agent` (never the harness Agent tool, never headless print scripts; tmux only where there is no Rex pane).

## Hierarchy and Exact Models / Efforts

```text
Lead (autonomous coordinator, claude, Fable 5.2)
└── minder  (ALWAYS claude, Fable 5.2 at medium: claude-fable-5-2)
    ├── builders       (claude, Opus 5.5 at xhigh, --permission-mode auto, auto-memory off, max 4 at once)
    ├── investigator   (claude, Opus 5.5 at xhigh: tools/dev/agy-help)
    ├── code review 1  (codex, Astra 6.2 at xhigh: tools/dev/astra-review, max 2 rounds)
    ├── code review 2  (claude, Opus 5.5 at xhigh: tools/dev/agy-review, max 2 rounds)
    └── visual design  (changes with visual design work use ALL THREE reviews:
                        agy-look [Opus 5.5 xhigh, by the pixel] + opus-look [Opus 5.5 xhigh, the design]
                        + astra-review [Astra 6.2 xhigh] & agy-review [Opus 5.5 xhigh])
```

**No helper is an Antigravity (`agy`, Gemini 4 Neon) one any more** (Ben, 2026-11-29: "for any agents that we currently use agy for please change them to use opus 5.5 on xhigh and also replace any still running with that. minders should change to be fable 5.2 on medium"). The front doors `tools/dev/agy-help`, `agy-review` and `agy-look` keep their names (and the names of what they start and write: `help-…`, `agyrev-…`, `agy-…`, `agy-review.md`, `agy-look.md`): the role each names is the same, the program behind it is a Claude Opus 5.5 at `xhigh`. `tools/dev/agents resume` refuses a helper that was an Antigravity one: start it anew with a brief that says what it did. (Olo's own support for Antigravity, in Terminal, Rex and the Token Pool, is the product's, and stays.)

- **Minders:** ALWAYS **Claude Fable 5.2 on `medium`** (`claude-fable-5-2`, `--effort medium`, `--permission-mode auto`, auto-memory off, `--role tab-minder`, `OLO_MINDER` set, the harness's own `Agent`/`Workflow` tools off). Its settings let what it coordinates with go ahead unasked (`olo agent list|status|read|watch|approve|send|stop|escalate|focus`, `tools/dev/agents` and the front doors, `agent-board`, reading), refuse what a builder is refused, `agents minder`, and the service's own `olo agent resume` (a helper comes back through `tools/dev/agents resume`, which knows whose it is and what program it was), and keep its file tools out of the repository, the reviews, the worktrees and the parent's records of every helper (`/var/tmp/olo-agents/.meta`): it writes in its own folder, less its own settings, brief and record. The shared folders are its to read by rule, not working directories (`--add-dir`): in one of those its file tools write unasked, and `--trust` would put each among the person's trusted folders. Started directly under the lead with `tools/dev/agents minder start [BRIEF.md]`. All builders, investigators, and reviewers run as child tabs under the minder.
- **Builders:** ALWAYS **Claude Opus 5.5 on `xhigh`** (`claude-opus-5-5`, `--effort xhigh`, `--permission-mode auto`, `"autoMemoryEnabled": false` + `CLAUDE_CODE_DISABLE_AUTO_MEMORY=1`; Ben, 2026-11-28). **At most four active builders at once** (across worktrees), each scoped to its own crate(s) so none clobbers another. Builders get `OLO_SUBAGENT=<name>` and `--disallowed-tools Agent Workflow` so they cannot spawn subagents of their own.
- **Second investigator:** **Claude Opus 5.5 on `xhigh`** (`tools/dev/agy-help BRIEF.md [DIR]`), run as a builder is (auto mode, auto-memory off, no agents of its own), in the repository, with its file tools kept out of it (an `Edit(…)` deny on the working tree) and the formatter and `clippy --fix` refused it there (they rewrite the tree where they are run): it writes in its own folder and its scratch, and builds a candidate fix in a worktree under its scratch. Its scratch (DIR, the brief's folder by default) is never in the repository: the front door refuses one that is.
- **Code Reviews (non-visual and visual changes, max 2 rounds each):**
  1. **Codex Astra 6.2 on `xhigh`** (`tools/dev/astra-review [--about "..."] [--tree DIR] [--no-wait] --working [PATH…] | FROM..TO [PATH…]`)
  2. **Claude Opus 5.5 on `xhigh`** (`tools/dev/agy-review [--about "..."] [--tree DIR] [--no-wait] --working [PATH…] | FROM..TO [PATH…]`). It runs `--restricted` (none of the person's settings files, so none of their grants; its shell given back by `--tools`) with `--permission-mode dontAsk` and a list of what it may run and read (the read-only commands less those an option or an operand makes write or run: no `find`, `awk`, `sort`, `uniq`, `xxd`, `sed`, no `git grep`; git's other reading ones as `git -C TREE …`; the tree, its own folder and the reviews kept, which a confirming round reads), and its file tools write its review and nothing else: what isn't on the list is refused to it, never asked, so it builds nothing and never waits on an approval. (A list, not a sandbox: `docs/TODO.md` has what a shell held only by its commands' names can still do.)
  Non-visual changes use these two reviewers only.
- **Visual Design Reviews (any change with visual design work — all three reviews):**
  1. **Claude Opus 5.5 on `xhigh`**: `tools/dev/agy-look` (pixel-level screenshot review: `--restricted`, the Read and Write tools alone, held to its own folder; its brief and record denied it) + `tools/dev/agy-review` (code review)
  2. **Codex Astra 6.2 on `xhigh`**: `tools/dev/astra-review` (code review)
  3. **Claude Opus 5.5 on `xhigh`** (`--permission-mode auto`, auto-memory disabled): `tools/dev/opus-look` (product/visual design review of screenshots)
- **Every Claude helper: auto-memory ALWAYS disabled, and the mode its role needs (Ben, 2026-11-28 & 2026-11-29):** `"autoMemoryEnabled": false` (in its `--settings`) + `CLAUDE_CODE_DISABLE_AUTO_MEMORY=1` (`--restricted` ignores `~/.claude/settings.json`), and `--permission-mode auto` (so routine commands auto-approve and only important/blocked prompts reach the minder), but the second code reviewer's `dontAsk` (and the service-created restricted Claude minders', which keep theirs). `tools/dev/agents` enforces each helper's model, effort, mode and settings (`launch_claude_builder`, `launch_investigator`, `launch_review`, `launch_opus`, `launch_minder`), and `tools/dev/agents-check` checks them: start helpers through it, never with a bare `claude` or `olo agent start`.
- **Claude Code says what is wrong with a helper's settings when it starts** (the first lines of its screen: `tools/dev/agents peek NAME`). Two it said of ours, 2026-11-29, both fixed and checked: a deny written `Write(//dir/**)` "never matches" (the rule for every file tool is `Edit(…)`), and a `*` before `:*` (`Bash(cargo +* install:*)`) "reads its * literally" (a pattern is written `Bash(cargo +* install)` and `Bash(cargo +* install *)`: ended at its word).
- **Escalation after 2 rounds:** Each builder gets at most 2 review rounds per reviewer by default. If critical outstanding issues remain after 2 rounds, the minder escalates to the lead (`olo agent escalate "..."`) so the lead can decide whether the builder misaligned, whether the design needs rethinking, how to steer it, and whether to authorize additional review rounds.

## Monitoring the Minder & Active Watches (Mandatory)

- **Lead (monitor the minder for approvals AND stalls):** Keep a background `olo agent watch <minder-id> --since CURSOR --on approval,question,escalation,error,exit --timeout 1800 --json` running (as a background command of your harness, so its return wakes you) from the moment the minder starts until it stops, restarting it immediately after every return (advancing `--since` on exit `0`, reusing `CURSOR` on exit `124`). Not `idle`/`done`: the minder rests at its prompt between its children's events, woken by its own background watch, so its coming to rest is no event (watch its first turn with them, to see it come up).
  - If the minder hits `waiting_approval`, inspect and answer it immediately so the person never has to approve the minder.
  - On watch timeout (`124`) while children are still running, inspect `olo agent status <minder-id> --json` (its `background_shells`) and `olo agent read <minder-id> --lines 40` to verify the minder's own background `olo agent watch` is alive; if the minder stalled, dropped its watch, or wedged, steer or restart it immediately. Look at it every half hour whatever your watch says (a minder at rest with an empty `background_shells` while its children run is stalled, and makes no event to tell you so: found that way, 2026-11-29).
- **Minder:** keeps an active watch (`olo agent watch --all --since CURSOR --on question,approval,escalation,idle,done,error,exit --timeout 840 --json`: 14 minutes, under the 15 a stall is given) on all subagents nested under it at all times, as ONE background command of its harness: started, its turn ended, woken when it returns. Never laps of a short watch in the foreground: each lap is a turn paid for with nothing to do (the Antigravity minder spent its whole allowance in ten hours of 90-second laps, 2026-11-29).
- Never run children (or a minder) without an active watch, and never double-watch the same child.

## Reliably Sending & Submitting Messages (CRITICAL)

- **NEVER run bare `olo agent send <ID> "TEXT"` without `--enter`!** Without `--enter`, `olo agent send` ONLY types/pastes text into the agent's prompt box and leaves it sitting unsubmitted (even though it prints `delivered=true`).
- **Prefer `tools/dev/agents say <NAME|ID> "TEXT"`** (or `tools/dev/agents minder say "TEXT"`). It accepts either a helper name or an owned `sa-*` Rex ID, ALWAYS sends `--enter --paste --verify --text`, and verifies that the prompt box actually cleared — safely retrying a single non-`--force` Enter if needed and failing loudly if the draft remains stuck.
- When calling `olo agent send` directly, **ALWAYS pass `--enter --paste --verify` (and `--json`)** and use single quotes (or `--file`) whenever the text contains backticks so the shell never expands them. After sending a long multi-line message to an already-working `agy` tab, spot-check `olo agent status <ID>` if unsure and press `olo agent send <ID> --key Enter` (only when no approval/question dialog is active) if the draft is still sitting in `>`.

## Commands (`tools/dev/agents`)

```sh
# Lead: start and talk to the minder (Claude Fable 5.2 medium)
tools/dev/agents minder start [BRIEF.md] [--name minder]
tools/dev/agents minder peek|log|say|stop

# Minder: start / resume / steer / approve / stop builders (Claude Opus 5.5 xhigh, auto-memory off, max 4 at once)
# (resume: never a helper that was an Antigravity one: start it anew)
tools/dev/agents start [--tree DIR] NAME CRATE BRIEF.md
tools/dev/agents resume NAME [--result FILE] [--session ID] "TEXT…"
tools/dev/agents list
tools/dev/agents watch [--for MIN] [--only NAME[,NAME…]]
tools/dev/agents peek NAME [LINES]
tools/dev/agents log NAME
tools/dev/agents say NAME [--now] "…"
tools/dev/agents approve NAME y|p|no
tools/dev/agents answer NAME N
tools/dev/agents keys NAME KEY…
tools/dev/agents stop NAME
tools/dev/agents forget NAME

# Code reviews (max 2 rounds each: Astra 6.2 xhigh, and Opus 5.5 xhigh)
tools/dev/astra-review [--about "…"] [--tree DIR] [--no-wait] --working [PATH…]
tools/dev/agy-review   [--about "…"] [--tree DIR] [--no-wait] --working [PATH…]
tools/dev/astra-review [--about "…"] [--tree DIR] [--no-wait] FROM..TO [PATH…]
tools/dev/agy-review   [--about "…"] [--tree DIR] [--no-wait] FROM..TO [PATH…]

# Visual design reviews (visual changes only; run alongside code reviews: Opus 5.5 xhigh by the pixel, Opus 5.5 xhigh of the design)
tools/dev/agy-look  [--about "…"] [--no-wait] PICTURE.png…
tools/dev/opus-look [--about "…"] [--no-wait] PICTURE.png…

# Collect a finished --no-wait review or look
tools/dev/agents collect NAME

# Subagent right-pane standup board (pre-allowed; auto-opens right split pane in Rex by default)
tools/dev/agent-board init --title NAME --role Builder --crate CRATE --goal "…" --now "…" --todo "…"
tools/dev/agent-board update --did "…" --now "…" --check-todo "…" --start-todo "…" --status testing
# Audit & auto-open any missing right-pane Standup board across all live board-owning children
# (builders, minders, investigators, QA explorers; verified reviewers exempt; required after ad-hoc `olo agent start`, passing `--env OLO_QA_DIR=...` when using a custom QA root)
tools/dev/agents ensure-boards
```

## Multi-Lead Isolation

`/var/tmp/olo-agents` may hold helpers from sibling checkouts (such as `olo.webv2`). `tools/dev/agents` records `root` and checks `olo agent list --all --fast --json` so `list`, `room`, `watch`, `tidy`, and `sweep_builds` operate strictly on this tab's subtree and checkout — never counting, modifying, or stopping another lead's helpers.

## Lead Final Verification and Landing

When the minder escalates that a builder's work has passed review and is ready:
1. Read the builder's report, the reviews under `/var/tmp/olo-reviews` (and screenshot reviews if visual), and inspect the diff (`git diff -- CRATE`).
2. Run the crate's tests and lints yourself (`jato test -p …`, `jato clippy`, and for visual changes `tsession review` / `ui-lint --tiles` and visually inspect the screenshots).
3. Commit cleanly (staging by path, never `-A`; recording what each reviewer found and what was done; checking no machine hostname or account leaks into the diff or message).
4. Have the minder stop (and once committed, `forget`) any finished builders no longer needed.
