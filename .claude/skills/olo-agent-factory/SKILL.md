---
name: olo-agent-factory
description: Operate and orchestrate persistent multi-agent fleets with Olo Agent Factory (`of` CLI and `olo-factoryd`) across all 4 supported harnesses (`claude`, `codex`, `agy`, and `pi`), plus daemon-owned jobs, counted resource slots, Tree Status Board, remote Host Token Pool management, direct host Antigravity (`agy`) sign-in, and remote Host Agent Screens (including zero-leak `op://` secret injection). Use whenever managing agent trees, verifying resumes, handling `/fork` safely, running daemon jobs, signing in to Antigravity on a host, or driving `olo-factoryd` on a host.
---

# Olo Agent Factory (`of` / `olo-factoryd`)

Olo Agent Factory is the unified persistent agent-tree daemon (`olo-factoryd`), CLI (`of`), and cross-platform multi-user desktop client (`olo-factory`, available on Olo Desktop, standalone Linux Wayland x86_64, and macOS ARM64). It runs side-by-side with legacy Olo Rex without touching it.

## Supported Harnesses (All 4 First-Class)

| Harness | CLI value | Session resume & native flags | Effort / Thinking verb | Compact verb |
|---|---|---|---|---|
| **Claude Code** | `claude` | `--resume <id>`, `--session-id <id>`, `--effort <level>` | `/effort <level>` (live) + manifest | `/compact` |
| **Codex** | `codex` | `codex resume <id>`, `-m <model>`, `-c model_reasoning_effort=<level>` | Manifest / restart (reported honestly) | `/compact` |
| **Antigravity** | `agy` | `--resume <id>`, `--model <model>`, `--effort <level>` | Manifest / CLI flag (reported honestly) | Reported honestly if unsupported |
| **Pi** | `pi` | `--session-id <id>`, `--fork <id>`, `--model <provider/id>`, `--thinking <level>`, `--exclude-tools` | `/thinking <level>` (live) + manifest | `/compact` |
| **Command** | `command` | Supervised non-agent shell/tool command in a PTY | N/A | N/A |

All 4 harnesses share:
- **Two-stage verified resume:** `olo-factoryd` backs up the harness session before resume, spawns with the recorded session ID, holds the first prompt until the live session ID matches, and verifies post-prompt step-count growth. Any mismatch halts and raises `resume_mismatch` rather than silently prompting a blank session.
- **Per-agent privilege drop:** Agents run with `PR_SET_NO_NEW_PRIVS=1` by default (even under a dedicated `olo-agent-factory` host user with sudoers for host ops) unless `allow_sudo = true` is explicitly set in the manifest.
- **Optional Landlock / bwrap path ACLs** (`allowed_write_paths`, `deny_paths`, `closed_paths`) and per-agent Token Pool opt-out (`allow_token_pool = false`, stripping pool proxy env vars).

## Quick Command Reference (`of`)

Every subcommand supports `--json`.

### Identity & Fork Safety
Always ask the daemon for your live identity instead of trusting inherited env vars:
```bash
of whoami --json
```
- When an operator runs `/fork` (including Claude Code moving the original conversation headless), `olo-factoryd` keeps the original as tree owner and marks the fork **read-only** (`FORK · READ-ONLY`).
- Mutating tree verbs from a read-only fork are rejected by the daemon until explicitly adopted:
```bash
of tree adopt <TREE_ID> <FORK_HANDLE> --from-fork
```
- Create a safe read-only fork in a dedicated new pane without disturbing the live agent:
```bash
of fork <TREE_ID> <HANDLE> [--as <NEW_HANDLE>]
```

### Persistent Agent Trees & Lifecycle
```bash
of tree list --json
of tree create tree.toml                                   # Create/upsert from TOML or JSON manifest
of tree export <TREE_ID> --toml                            # Export current tree as reproducible TOML
of tree up <TREE_ID> [--tag builders] [--stagger-ms 2000]  # Idempotent; Unknown counts as running
of tree pause <TREE_ID> [--tag builders] [--provider claude] [--message "Stand by"]
of tree drain <TREE_ID> [--tag builders] [--provider claude] [--message "Wrap up"]
of tree restore <TREE_ID> [--swap anthropic=claude-backup-2] [--message "Resume"]
```

### Individual Agents & Session Import
```bash
of list [--tree <TREE_ID>] [--tag builders] --json
of agent add <TREE_ID> <HANDLE> --cli <claude|codex|agy|pi|command> --cwd /path [--model M] [--effort E] [--parent P] [--tag T] [--full-permissions] [--auto-approve] [--keep-going] [--allow-sudo] [--start]
of lead launch <TREE_ID> --cli <claude|codex|agy|pi> --cwd /path [--handle lead] [--model M] [--effort E] [--full-permissions] [--auto-approve] [--keep-going] [--allow-sudo]
of assist <TREE_ID> <HANDLE> [--auto-approve on|off] [--keep-going on|off] [--full-permissions on|off] [--allow-sudo on|off]
of start <TREE_ID> <HANDLE>
of stop <TREE_ID> <HANDLE> [--tree]                        # Safe stop: never prunes record or session
of prune <TREE_ID> <HANDLE>                                # Explicit prune of stopped agent record
of read <TREE_ID> <HANDLE> [--lines 80] [--raw]
of verb <TREE_ID> <HANDLE> compact
of verb <TREE_ID> <HANDLE> set-effort <low|medium|high|xhigh|max>
of verb <TREE_ID> <HANDLE> context --json
of wait-state <TREE_ID> <HANDLE> <working|waiting-for-lead|waiting-for-checks|waiting-for-lane:NAME>
of status-note <TREE_ID> <HANDLE> "short sidebar note"
of session import <TREE_ID> <HANDLE> --cli <claude|codex|agy|pi> --from-home /home/ben --id <CONV_ID> --cwd /path [--target-cwd /new/path]
```

### Durable Event Inbox (`of watch`), Messaging, Keys & Approvals
```bash
# Role-bound cursor: prints standing approval/question boxes FIRST, waiting_for_lead list,
# then new events + full last_message. Cursor advances explicitly via --ack <SEQ> (or --auto-ack).
of watch <TREE_ID> --role lead --timeout 60 [--ack <SEQ>] [--auto-ack] [--full] --json

# Tagged group sends with structured delivery receipts & optional durable pinning (re-injected after compaction)
of send <TREE_ID> --tag builders --pin "Rebase onto main before running suite"
of tell <TREE_ID>/<HANDLE> "Review findings attached" [--file PATH] [--reply-to SID] [--relayed-from PERSON]

# Send a named key (esc, ctrl-c, enter, tab, shift-tab, up, down, left, right, shift-left) to unblock menus
of key <TREE_ID> <HANDLE> esc

# Structured approvals: --allow-mode-change is REQUIRED for choices that change permission mode
of approve <TREE_ID> <HANDLE> <APPROVAL_ID> 1
of approve <TREE_ID> <HANDLE> <APPROVAL_ID> 2 --allow-mode-change
of answer <TREE_ID> <HANDLE> <QUESTION_ID> "Answer text"
of slow-menu <TREE_ID> <HANDLE> --keep-waiting
```

### Daemon-Owned Jobs & Counted Resource Slots
Jobs run under `olo-factoryd` (surviving `/fork`, compaction, and agent restarts) with named exclusive locks, counted resource slots, live stdout/stderr streaming to `$STATE_DIR/jobs/`, real process-group cancellation, and `job_finished` events delivered to the tree's inbox:
```bash
of slot set build 4
of slot list --json
of slot exec build -- jato test -p shiftup-billing         # Acquire/hold slot around a foreground command
of job run <TREE_ID> landing-gate --lock landing-gate --slot build --cwd /repo --retry-on-capacity -- tools/land-batch 4
of job wait <JOB_ID> [--timeout 300]                       # Block until job finishes and return its exit code
of job list <TREE_ID> --json
of job cancel <JOB_ID>
```

### Built-In Tree Status Board
```bash
of board get <TREE_ID> --json
of board add <TREE_ID> doing "Landing batch 4" --owner lead
of board rm <TREE_ID> <ENTRY_ID>
```
Sections: `doing`, `next`, `blocked_on`, `decisions_for_owner`.

### Remote Host Token Pool, Scoped Passwords Vault, Direct Antigravity (`agy`) Sign-In & Remote Agent Screens
All four are first-class in `of` and in the `Olo Agent Factory` desktop client on **all platforms** (Olo Desktop, standalone Linux Wayland, and macOS ARM64):
```bash
# Scoped Lead & Subagent Passwords Vault (encrypted at rest; auto-flows to Agent Screens!)
of vault list <TREE_ID> [--agent <HANDLE>] --json
of vault import <TREE_ID> "op://Work/Staging Stripe"       # Imports from local Olo Passwords / 1Password into Lead Vault
printf '%s' "$SECRET" | of vault add <TREE_ID> "Staging Admin" --username qa@ex.com --password-stdin --url https://staging.ex.com
of vault grant <TREE_ID> <ITEM_ID> --to qa-agy-01 --ttl 30m --fields username,password --note "Checkout QA"
of vault revoke <TREE_ID> <GRANT_ID>                       # Immediately strips subagent & Agent Screen access
of vault get <TREE_ID> <ITEM_ID> --field password          # Enforces caller/grant authorization (lead/operator or valid screen token)
of vault rm <TREE_ID> <ITEM_ID>

# Providers (Token Pool on/off per harness + Direct Account Sign-In — auto-restarts & resumes live agents!)
of provider list --json
of provider pool <claude|codex|pi> on|off                  # Toggles Token Pool & auto-restarts live agents with verified resume
of provider login <claude|codex|agy>                       # Direct OAuth/device-auth sign-in (auto-restarts & resumes live agents)

# Remote Host Token Pool Accounts (Claude / Codex / Pi)
of pool status --json
of pool add <ID> <PROVIDER> "<LABEL>" --email user@example.com --priority 10 --op-ref "op://Team/Claude"
of pool enable <ID>
of pool disable <ID>
of pool rm <ID>

# Direct Host Antigravity (`agy`) Account Shortcuts (always direct — outside Token Pool)
of agy status --json
of agy login                                               # Prints Google OAuth URL, prompts for authorization code
# (Or from the desktop app: Providers tab -> per-harness Token Pool toggles & Switch… buttons, or Factory → Sign In / Change Antigravity Account…)

# Remote Host Agent Screens (viewable & interactive on all platforms; inherit owning agent's vault!)
of screen list --json
of screen create "QA Desktop" --width 1280 --height 800 --assign qa-agy-01
of screen assign <SCREEN_ID> qa-agy-01
of screen vault <SCREEN_ID> --json                         # Lists credentials currently flowing to this screen
of screen fill <SCREEN_ID> <ITEM_ID> [username|password]   # Injects directly into screen (zero transcript leak)
of screen paste-secret <TREE_ID> <HANDLE> <SCREEN_ID> "op://Vault/Item/password"
of screen stop <SCREEN_ID>
```
> **Automatic Agent Screen vault flow:** Every Remote Agent Screen assigned to an agent automatically inherits that exact agent's vault scope (the lead's full vault, or a subagent's active non-expired temporary grants) via a metadata-only `0600` manifest and a live `<screen_dir>/bin/op` shim on `PATH`. Plaintext secrets never sit on disk and access vanishes immediately when a grant expires or is revoked.
> **Zero-leak secrets:** `of screen fill` and `of screen paste-secret` inject directly into the remote virtual screen — plaintext is never printed, logged, or returned to any agent.
> **Safe Antigravity switching:** `of agy login` and the desktop sign-in dialog run `agy` in a private `0700` staging home without Token Pool proxy env vars, and only replace `$HOME/.gemini/antigravity-cli/antigravity-oauth-token` (`0600`, atomic rename) after Google returns a valid token. Cancelling leaves any existing sign-in untouched.

### Host Provisioning & Safe Upgrades
```bash
# Provision dedicated `olo-agent-factory` user (least-privilege by default; pass --allow-sudo only if explicitly desired)
sudo of setup-host --user olo-agent-factory --dry-run
sudo of setup-host --user olo-agent-factory --pubkey "ssh-ed25519 AAAA..."

# Adopt an existing host user's fleet & CLI stores in place
sudo of setup-host --adopt-user ben

# Hold daemon SIGURG hot-upgrade during critical runs
of daemon hold --until <EPOCH_MS> --reason "landing batch 4"
of daemon unhold
of status --json
```

## Multi-User Connections (`op://`)
Operators connect from `Olo Agent Factory` (Olo Desktop, Linux Wayland x86_64, or macOS ARM64) by adding a host (`olo-agent-factory@host`), pasting an `op://VAULT/ITEM` SSH key reference (resolved in memory via `op`, never written to disk), and entering their handle and email. The client bootstraps a post-quantum **CNSA 2.0 QUIC** tunnel (ML-DSA-87 SHA-384 pinned) over SSH. Shared team keys record claimed handles; optional per-user keys show as `verified key` in audit logs and presence.
