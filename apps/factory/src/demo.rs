//! Realistic, mathematically coherent demo fixture (`OLO_FACTORY_DEMO=1`)
//! covering all 4 harnesses (`claude`, `codex`, `agy`, `pi`), fork badges,
//! standing approval boxes, capacity vs quota states, Tree Status Board,
//! daemon Jobs & Resource Slots, Token Pool accounts, Remote Agent Screens,
//! and multi-user presence — used for `ui-lint --tiles` and visual reviews!

use std::io::Cursor;

use image::{ImageEncoder, RgbaImage, codecs::png::PngEncoder};
use olo_factory_proto::{
    AgentState, AgentView, AgyAuthStatus, ApprovalBox, ApprovalChoice, AuthLevel, BoardEntry, BoardSection, CliKind, DaemonStatus, Effort, JobRecord, JobStatus, LaneSpec, PROTOCOL_VERSION,
    PoolAccountInfo, PoolStatus, PresenceEntry, ProviderConfigInfo, RemoteScreenInfo, ResourceStats, SessionLineage, SlotInfo, TreeSummary, UsageStats, UserProfile, VaultGrantInfo, VaultItemSummary,
    VaultSnapshot, WaitState, now_ms,
};

pub struct DemoBundle {
    pub status: DaemonStatus,
    pub profile: UserProfile,
    pub trees: Vec<TreeSummary>,
    pub agents: Vec<AgentView>,
    pub board: Vec<BoardEntry>,
    pub jobs: Vec<JobRecord>,
    pub slots: Vec<SlotInfo>,
    pub pool: PoolStatus,
    pub providers: Vec<ProviderConfigInfo>,
    pub agy_auth: AgyAuthStatus,
    pub vault: VaultSnapshot,
    pub screens: Vec<RemoteScreenInfo>,
    pub presence: Vec<PresenceEntry>,
    pub terminal_samples: Vec<(String, String)>,
    pub screen_png: Vec<u8>,
}

pub fn build_demo() -> DemoBundle {
    let now = now_ms();
    let trees = vec![
        TreeSummary {
            tree_id: "shiftup-v2".into(),
            name: "ShiftUp v2 Fleet".into(),
            root_cwd: "/home/olo-agent-factory/src/shiftup".into(),
            owner_role_handle: Some("lead".into()),
            total_agents: 6,
            live_agents: 5,
            attention_count: 2,
        },
        TreeSummary {
            tree_id: "olo".into(),
            name: "Olo Desktop".into(),
            root_cwd: "/home/olo-agent-factory/src/olo".into(),
            owner_role_handle: Some("olo-lead".into()),
            total_agents: 2,
            live_agents: 2,
            attention_count: 0,
        },
    ];

    let approval_box = ApprovalBox {
        approval_id: "app-codex-01".into(),
        tool: Some("bash".into()),
        command: Some("jato test -p shiftup-billing".into()),
        summary: "Run billing integration tests in isolated worktree".into(),
        choices: vec![
            ApprovalChoice { index: 1, label: "Allow Once".into(), changes_mode: false, safe_once: true, is_reject: false },
            ApprovalChoice { index: 2, label: "Always Allow jato test".into(), changes_mode: true, safe_once: false, is_reject: false },
            ApprovalChoice { index: 3, label: "Deny".into(), changes_mode: false, safe_once: false, is_reject: true },
        ],
        raw_box: "Would you like to run:\n$ jato test -p shiftup-billing\n1. Yes (allow once)\n2. Yes, and don't ask again\n3. No".into(),
        raised_at: now - 45_000,
        reraise_count: 0,
    };

    let agents = vec![
        AgentView {
            agent_id: "ag-lead".into(),
            handle: "lead".into(),
            tree_id: "shiftup-v2".into(),
            parent_handle: None,
            role: Some("lead".into()),
            tags: vec!["orchestrator".into()],
            cli: CliKind::Claude,
            model: Some("claude-opus-5-5".into()),
            effort: Some(Effort::Max),
            cwd: "/home/olo-agent-factory/src/shiftup".into(),
            provider_account: Some("claude-work-1".into()),
            state: AgentState::Working,
            wait_state: WaitState::Working,
            status_note: Some("Coordinating batch 4 landing gate".into()),
            lineage: SessionLineage { conversation_id: Some("5315ec09".into()), cli_session_id: Some("5315ec09".into()), step_count: 148, resume_verified: true, ..Default::default() },
            usage: UsageStats {
                context_used_tokens: 92_400,
                context_limit_tokens: 200_000,
                context_pct: 46.2,
                cache_hit_pct: 89.4,
                input_tokens: 412_000,
                output_tokens: 28_500,
                quota_remaining_pct: Some(74.0),
                quota_reset_at: None,
            },
            resources: ResourceStats { cpu_pct: 12.4, rss_bytes: 312 * 1024 * 1024, proc_count: 3 },
            lane: LaneSpec { worktree: Some("main".into()), branch: Some("main".into()), dev_instance: None, folder: None },
            owner_label: Some("ben".into()),
            has_pty: true,
            pty_id: Some("pty-lead".into()),
            pid: Some(41001),
            screen_id: None,
            last_message: Some("Batch 4 green on 3 of 4 lanes; waiting on b-codex-04 billing test approval.".into()),
            pinned_inbox_count: 2,
            auto_approve: false,
            keep_going: true,
            full_permissions: true,
            allow_sudo: false,
            updated_at: now,
        },
        AgentView {
            agent_id: "ag-codex".into(),
            handle: "b-codex-04".into(),
            tree_id: "shiftup-v2".into(),
            parent_handle: Some("lead".into()),
            role: Some("builder".into()),
            tags: vec!["builders".into(), "billing".into()],
            cli: CliKind::Codex,
            model: Some("gpt-6.2-codex".into()),
            effort: Some(Effort::XHigh),
            cwd: "/home/olo-agent-factory/wt/b-codex-04".into(),
            provider_account: Some("openai-team".into()),
            state: AgentState::WaitingApproval(approval_box),
            wait_state: WaitState::WaitingForLead,
            status_note: Some("Ready to run billing integration suite".into()),
            lineage: SessionLineage { conversation_id: Some("cdx-019a88b2".into()), step_count: 64, resume_verified: true, ..Default::default() },
            usage: UsageStats {
                context_used_tokens: 68_000,
                context_limit_tokens: 192_000,
                context_pct: 35.4,
                cache_hit_pct: 82.1,
                input_tokens: 245_000,
                output_tokens: 19_200,
                quota_remaining_pct: Some(61.0),
                quota_reset_at: None,
            },
            resources: ResourceStats { cpu_pct: 1.8, rss_bytes: 224 * 1024 * 1024, proc_count: 2 },
            lane: LaneSpec { worktree: Some("wt/b-codex-04".into()), branch: Some("feat/billing-ledger".into()), dev_instance: Some("dev-4".into()), folder: None },
            owner_label: Some("ben".into()),
            has_pty: true,
            pty_id: Some("pty-codex".into()),
            pid: Some(41019),
            screen_id: None,
            last_message: Some("Implemented ledger idempotency fix; requesting approval for integration tests.".into()),
            pinned_inbox_count: 1,
            auto_approve: false,
            keep_going: false,
            full_permissions: false,
            allow_sudo: false,
            updated_at: now,
        },
        AgentView {
            agent_id: "ag-pi".into(),
            handle: "b-pi-11".into(),
            tree_id: "shiftup-v2".into(),
            parent_handle: Some("lead".into()),
            role: Some("builder".into()),
            tags: vec!["builders".into(), "pi".into()],
            cli: CliKind::Pi,
            model: Some("ep/deepseek-v4.1".into()),
            effort: Some(Effort::Max),
            cwd: "/home/olo-agent-factory/wt/b-pi-11".into(),
            provider_account: Some("pi-local-ep".into()),
            state: AgentState::Working,
            wait_state: WaitState::WaitingForChecks,
            status_note: Some("Holding build slot 2/2 — running jato test".into()),
            lineage: SessionLineage { conversation_id: Some("pi-9901f2aa".into()), step_count: 91, resume_verified: true, ..Default::default() },
            usage: UsageStats {
                context_used_tokens: 184_000,
                context_limit_tokens: 524_000,
                context_pct: 35.1,
                cache_hit_pct: 91.2,
                input_tokens: 620_000,
                output_tokens: 41_800,
                quota_remaining_pct: Some(98.0),
                quota_reset_at: None,
            },
            resources: ResourceStats { cpu_pct: 188.5, rss_bytes: 1_420 * 1024 * 1024, proc_count: 14 },
            lane: LaneSpec { worktree: Some("wt/b-pi-11".into()), branch: Some("perf/query-plan".into()), dev_instance: Some("dev-11".into()), folder: None },
            owner_label: Some("ben".into()),
            has_pty: true,
            pty_id: Some("pty-pi".into()),
            pid: Some(41044),
            screen_id: None,
            last_message: Some("Running full query-plan benchmark under build slot.".into()),
            pinned_inbox_count: 1,
            auto_approve: true,
            keep_going: true,
            full_permissions: false,
            allow_sudo: false,
            updated_at: now,
        },
        AgentView {
            agent_id: "ag-agy".into(),
            handle: "qa-agy-01".into(),
            tree_id: "shiftup-v2".into(),
            parent_handle: Some("lead".into()),
            role: Some("qa".into()),
            tags: vec!["qa".into(), "screen".into()],
            cli: CliKind::Antigravity,
            model: Some("gemini-4-neon".into()),
            effort: Some(Effort::XHigh),
            cwd: "/home/olo-agent-factory/qa-checkout".into(),
            provider_account: Some("google-qa".into()),
            state: AgentState::ProviderCapacity { provider: "google".into(), retry_after_secs: Some(25), detail: "HTTP 503 temporary capacity (retrying — not a quota pause)".into() },
            wait_state: WaitState::Working,
            status_note: Some("Verifying checkout flow on scr-qa01 (no Token Pool)".into()),
            lineage: SessionLineage { conversation_id: Some("agy-7731c0de".into()), step_count: 42, resume_verified: true, ..Default::default() },
            usage: UsageStats {
                context_used_tokens: 112_000,
                context_limit_tokens: 1_000_000,
                context_pct: 11.2,
                cache_hit_pct: 78.0,
                input_tokens: 310_000,
                output_tokens: 15_400,
                quota_remaining_pct: Some(88.0),
                quota_reset_at: None,
            },
            resources: ResourceStats { cpu_pct: 24.0, rss_bytes: 540 * 1024 * 1024, proc_count: 5 },
            lane: LaneSpec { worktree: Some("qa-checkout".into()), branch: Some("main".into()), dev_instance: Some("qa".into()), folder: None },
            owner_label: Some("maya".into()),
            has_pty: true,
            pty_id: Some("pty-agy".into()),
            pid: Some(41078),
            screen_id: Some("scr-qa01".into()),
            last_message: Some("Checkout UI verified at 1x/2x; retrying final API check after 503.".into()),
            pinned_inbox_count: 1,
            auto_approve: true,
            keep_going: false,
            full_permissions: false,
            allow_sudo: false,
            updated_at: now,
        },
        AgentView {
            agent_id: "ag-fork".into(),
            handle: "lead-fork-7a2b".into(),
            tree_id: "shiftup-v2".into(),
            parent_handle: Some("lead".into()),
            role: Some("fork".into()),
            tags: vec!["read-only".into()],
            cli: CliKind::Claude,
            model: Some("claude-opus-5-5".into()),
            effort: Some(Effort::High),
            cwd: "/home/olo-agent-factory/src/shiftup".into(),
            provider_account: Some("claude-work-1".into()),
            state: AgentState::Idle,
            wait_state: WaitState::WaitingForLead,
            status_note: Some("Read-only fork for architecture Q&A".into()),
            lineage: SessionLineage {
                conversation_id: Some("7a2b9900-fork".into()),
                fork_of_session_id: Some("5315ec09".into()),
                is_fork: true,
                read_only_fork: true,
                step_count: 150,
                resume_verified: true,
                ..Default::default()
            },
            usage: UsageStats { context_used_tokens: 94_000, context_limit_tokens: 200_000, context_pct: 47.0, cache_hit_pct: 92.0, ..Default::default() },
            resources: ResourceStats { cpu_pct: 0.2, rss_bytes: 190 * 1024 * 1024, proc_count: 1 },
            lane: LaneSpec::default(),
            owner_label: Some("ben".into()),
            has_pty: true,
            pty_id: Some("pty-fork".into()),
            pid: Some(41102),
            screen_id: None,
            last_message: Some("Answered architecture review question (read-only fork — tree writes blocked).".into()),
            pinned_inbox_count: 0,
            auto_approve: false,
            keep_going: false,
            full_permissions: false,
            allow_sudo: false,
            updated_at: now,
        },
        AgentView {
            agent_id: "ag-rev".into(),
            handle: "rev-sec-09".into(),
            tree_id: "shiftup-v2".into(),
            parent_handle: Some("lead".into()),
            role: Some("reviewer".into()),
            tags: vec!["reviewers".into()],
            cli: CliKind::Claude,
            model: Some("claude-opus-5-5".into()),
            effort: Some(Effort::XHigh),
            cwd: "/home/olo-agent-factory/wt/b-codex-04".into(),
            provider_account: Some("claude-work-1".into()),
            state: AgentState::Done,
            wait_state: WaitState::Working,
            status_note: Some("Transcript archived; auto-closed after 10m".into()),
            lineage: SessionLineage { conversation_id: Some("rev-09-done".into()), step_count: 8, resume_verified: true, ..Default::default() },
            usage: UsageStats { context_used_tokens: 31_000, context_limit_tokens: 200_000, context_pct: 15.5, cache_hit_pct: 71.0, ..Default::default() },
            resources: ResourceStats::default(),
            lane: LaneSpec::default(),
            owner_label: Some("ben".into()),
            has_pty: false,
            pty_id: None,
            pid: None,
            screen_id: None,
            last_message: Some("Security review passed with 0 blockers; 1 minor naming note logged.".into()),
            pinned_inbox_count: 0,
            auto_approve: false,
            keep_going: false,
            full_permissions: false,
            allow_sudo: false,
            updated_at: now - 300_000,
        },
    ];

    let board = vec![
        BoardEntry {
            id: "b1".into(),
            tree_id: "shiftup-v2".into(),
            section: BoardSection::Doing,
            text: "Landing batch 4 (billing ledger + query plan)".into(),
            owner: Some("lead".into()),
            updated_by: "lead".into(),
            updated_at: now,
        },
        BoardEntry {
            id: "b2".into(),
            tree_id: "shiftup-v2".into(),
            section: BoardSection::Doing,
            text: "Verify checkout flows on scr-qa01".into(),
            owner: Some("qa-agy-01".into()),
            updated_by: "qa-agy-01".into(),
            updated_at: now,
        },
        BoardEntry {
            id: "b3".into(),
            tree_id: "shiftup-v2".into(),
            section: BoardSection::Next,
            text: "Rotate Claude pool account when quota < 15%".into(),
            owner: Some("lead".into()),
            updated_by: "lead".into(),
            updated_at: now,
        },
        BoardEntry {
            id: "b4".into(),
            tree_id: "shiftup-v2".into(),
            section: BoardSection::BlockedOn,
            text: "b-codex-04 awaiting approval for jato test -p shiftup-billing".into(),
            owner: Some("b-codex-04".into()),
            updated_by: "b-codex-04".into(),
            updated_at: now,
        },
        BoardEntry {
            id: "b5".into(),
            tree_id: "shiftup-v2".into(),
            section: BoardSection::DecisionsForOwner,
            text: "Approve production release window for batch 4".into(),
            owner: Some("ben".into()),
            updated_by: "lead".into(),
            updated_at: now,
        },
    ];

    let jobs = vec![
        JobRecord {
            job_id: "job-land-04".into(),
            tree_id: "shiftup-v2".into(),
            requested_by: Some("lead".into()),
            name: "landing-gate-batch4".into(),
            command: vec!["tools/land-batch".into(), "4".into()],
            cwd: "/home/olo-agent-factory/src/shiftup".into(),
            lock_name: Some("landing-gate".into()),
            slot_name: Some("build".into()),
            status: JobStatus::Running,
            exit_code: None,
            output_path: Some("/var/tmp/shiftup/land-4.log".into()),
            summary: Some("Running workspace tests (slot build 1/2)".into()),
            retry_on_capacity: false,
            retries: 0,
            created_at: now - 90_000,
            started_at: Some(now - 85_000),
            finished_at: None,
        },
        JobRecord {
            job_id: "job-rev-09".into(),
            tree_id: "shiftup-v2".into(),
            requested_by: Some("lead".into()),
            name: "review-billing-sec".into(),
            command: vec!["of".into(), "review".into(), "billing".into()],
            cwd: "/home/olo-agent-factory/wt/b-codex-04".into(),
            lock_name: None,
            slot_name: None,
            status: JobStatus::Succeeded,
            exit_code: Some(0),
            output_path: Some("/var/tmp/shiftup/rev-09.md".into()),
            summary: Some("0 blockers; transcript archived".into()),
            retry_on_capacity: true,
            retries: 0,
            created_at: now - 420_000,
            started_at: Some(now - 418_000),
            finished_at: Some(now - 300_000),
        },
    ];

    let slots = vec![
        SlotInfo { name: "build".into(), capacity: 2, held_by: vec!["landing-gate-batch4".into(), "b-pi-11".into()], queued: vec!["b-codex-04".into()] },
        SlotInfo { name: "db-migrate".into(), capacity: 1, held_by: Vec::new(), queued: Vec::new() },
    ];

    // Mathematically coherent Token Pool accounts (sums match PoolStatus totals exactly: 4.8 + 3.1 + 1.9 = 9.8M).
    let pool_accounts = vec![
        PoolAccountInfo {
            id: "claude-work-1".into(),
            provider: "anthropic".into(),
            label: "ShiftUp Claude Primary".into(),
            email: Some("ben@shiftup.ai".into()),
            enabled: true,
            priority: 1,
            status: "healthy".into(),
            quota_remaining_pct: Some(74.0),
            reset_at: None,
            requests_hour: 184,
            tokens_today: 4_800_000,
            errors_hour: 0,
            last_error: None,
        },
        PoolAccountInfo {
            id: "openai-team".into(),
            provider: "openai".into(),
            label: "Codex Team Pool".into(),
            email: Some("eng@shiftup.ai".into()),
            enabled: true,
            priority: 2,
            status: "healthy".into(),
            quota_remaining_pct: Some(61.0),
            reset_at: None,
            requests_hour: 132,
            tokens_today: 3_100_000,
            errors_hour: 1,
            last_error: None,
        },
        PoolAccountInfo {
            id: "claude-backup-2".into(),
            provider: "anthropic".into(),
            label: "ShiftUp Claude Backup".into(),
            email: Some("ops@shiftup.ai".into()),
            enabled: true,
            priority: 3,
            status: "warning".into(),
            quota_remaining_pct: Some(18.0),
            reset_at: None,
            requests_hour: 46,
            tokens_today: 1_900_000,
            errors_hour: 2,
            last_error: Some("approaching 5h rolling quota".into()),
        },
    ];
    let pool = PoolStatus {
        running: true,
        listen_addr: "127.0.0.1:17921".into(),
        total_requests_hour: pool_accounts.iter().map(|a| a.requests_hour).sum(),
        total_tokens_today: pool_accounts.iter().map(|a| a.tokens_today).sum(),
        accounts: pool_accounts,
    };

    let screens = vec![
        RemoteScreenInfo {
            screen_id: "scr-qa01".into(),
            name: "QA Headless Desktop".into(),
            width: 1280,
            height: 800,
            scale_pct: 100,
            running: true,
            assigned_agent: Some("qa-agy-01".into()),
            active_app: Some("Google Chrome — Staging Checkout".into()),
            pid: Some(41205),
            created_at: now - 3_600_000,
        },
        RemoteScreenInfo {
            screen_id: "scr-docs".into(),
            name: "Docs Preview Browser".into(),
            width: 1440,
            height: 900,
            scale_pct: 100,
            running: false,
            assigned_agent: None,
            active_app: None,
            pid: None,
            created_at: now - 7_200_000,
        },
    ];

    let presence = vec![
        PresenceEntry {
            handle: "ben".into(),
            display_name: "Ben".into(),
            focused_agent: Some("lead".into()),
            auth_level: AuthLevel::VerifiedKey { fingerprint: "SHA256:ed25519-ben".into() },
            connected_at: now - 1_200_000,
        },
        PresenceEntry {
            handle: "maya".into(),
            display_name: "Maya".into(),
            focused_agent: Some("qa-agy-01".into()),
            auth_level: AuthLevel::ClaimedHandle { handle: "maya".into(), email: "maya@shiftup.ai".into() },
            connected_at: now - 300_000,
        },
    ];

    let terminal_samples = vec![
        (
            "lead".into(),
            "\x1b[1;33m● Olo Agent Factory\x1b[0m — shiftup-v2/lead (Claude Opus 5.5 · max · session 5315ec09)\r\n\
             \x1b[90m────────────────────────────────────\x1b[0m\r\n\
             \x1b[32m✓\x1b[0m Verified resume: conversation 5315ec09 loaded (steps: 147 → 148)\r\n\
             \x1b[36m[job]\x1b[0m landing-gate-batch4 acquired lock landing-gate and slot build (1/2)\r\n\
             \x1b[33m[inbox]\x1b[0m Standing approval box on b-codex-04: jato test -p shiftup-billing\r\n\
             \x1b[36m[peer ← jato-agent]\x1b[0m Jato 0.22.11 verified green; zero cache invalidation.\r\n\
             \r\n\
             Coordinating batch 4 landing checks. Monitoring durable event inbox cursor #4182.\r\n\
             ❯ "
            .into(),
        ),
        (
            "b-codex-04".into(),
            "\x1b[1;36m● Codex\x1b[0m — shiftup-v2/b-codex-04 (gpt-6.2-codex · xhigh · wt/b-codex-04)\r\n\
             \x1b[90m────────────────────────────────────\x1b[0m\r\n\
             Updated billing ledger idempotency key constraint + unit tests.\r\n\
             \x1b[33mApproval requested:\x1b[0m $ jato test -p shiftup-billing\r\n\
             Waiting for operator or lead approval (approval_id=app-codex-01). "
                .into(),
        ),
        (
            "b-pi-11".into(),
            "\x1b[1;35m● Pi\x1b[0m — shiftup-v2/b-pi-11 (ep/deepseek-v4.1 · max · wt/b-pi-11)\r\n\
             \x1b[90m────────────────────────────────────\x1b[0m\r\n\
             \x1b[32m✓\x1b[0m Acquired counted slot build (2/2 active)\r\n\
             Running jato test -p shiftup-query-plan...\r\n\
             test planner::batch_join_cost ... ok (14ms)\r\n\
             test planner::index_pushdown ... ok (22ms)\r\n"
                .into(),
        ),
        (
            "qa-agy-01".into(),
            "\x1b[1;34m● Antigravity\x1b[0m — shiftup-v2/qa-agy-01 (gemini-4-neon · xhigh · scr-qa01)\r\n\
             \x1b[90m────────────────────────────────────\x1b[0m\r\n\
             \x1b[32m✓\x1b[0m Token Pool stripped by daemon policy (allow_token_pool=false)\r\n\
             \x1b[32m✓\x1b[0m Verified staging checkout UI at 1× and 2× on remote screen scr-qa01\r\n\
             \x1b[33m⚠\x1b[0m HTTP 503 temporary provider capacity — retrying in 25s (tree quota unaffected).\r\n"
                .into(),
        ),
        (
            "lead-fork-7a2b".into(),
            "\x1b[1;33mRead-only fork\x1b[0m — forked from 5315ec09 (active session 7a2b9900)\r\n\
             \x1b[90m────────────────────────────────────\x1b[0m\r\n\
             Tree writes are blocked by olo-factoryd until you click Adopt Tree.\r\n\
             Peer replies for session 5315ec09 continue routing strictly to lead.\r\n\
             ❯ "
            .into(),
        ),
    ];

    // Synthesize a clean 640×400 remote screen preview PNG (BeOS window with toolbar, staging checkout cards & blue CTA).
    let (pw, ph) = (640u32, 400u32);
    let mut img = RgbaImage::new(pw, ph);
    for (x, y, px) in img.enumerate_pixels_mut() {
        let in_win = (32..608).contains(&x) && (40..368).contains(&y);
        let in_tab = (32..246).contains(&x) && (18..40).contains(&y);
        let in_url = (44..596).contains(&x) && (50..74).contains(&y);
        let in_content = (40..600).contains(&x) && (82..360).contains(&y);
        let in_card_left = (56..348).contains(&x) && (102..338).contains(&y);
        let in_card_right = (364..584).contains(&x) && (102..338).contains(&y);
        let in_btn = (384..564).contains(&x) && (286..320).contains(&y);
        let in_header_bar = (56..348).contains(&x) && (102..130).contains(&y);
        let in_row1 = (72..292).contains(&x) && (150..164).contains(&y);
        let in_row2 = (72..252).contains(&x) && (180..194).contains(&y);
        let in_row3 = (72..312).contains(&x) && (210..224).contains(&y);
        let in_sum1 = (384..520).contains(&x) && (132..146).contains(&y);
        let in_sum2 = (384..490).contains(&x) && (162..176).contains(&y);
        let rgba = if in_tab {
            if x == 32 || x == 245 || y == 18 { [72, 58, 16, 255] } else { [244, 204, 58, 255] }
        } else if in_btn {
            [42, 134, 224, 255]
        } else if in_header_bar {
            [232, 238, 246, 255]
        } else if in_row1 || in_row2 || in_row3 || in_sum1 || in_sum2 {
            [180, 192, 206, 255]
        } else if in_card_left || in_card_right {
            let border = (in_card_left && (x == 56 || x == 347 || y == 102 || y == 337)) || (in_card_right && (x == 364 || x == 583 || y == 102 || y == 337));
            if border { [196, 206, 218, 255] } else { [255, 255, 255, 255] }
        } else if in_content {
            [244, 247, 251, 255]
        } else if in_url {
            if x == 44 || x == 595 || y == 50 || y == 73 { [146, 158, 174, 255] } else { [255, 255, 255, 255] }
        } else if in_win {
            if x == 32 || x == 607 || y == 40 || y == 367 { [45, 56, 70, 255] } else { [218, 224, 232, 255] }
        } else {
            let g = 20 + ((y * 28) / ph) as u8;
            [g, g + 16, g + 38, 255]
        };
        *px = image::Rgba(rgba);
    }
    let mut screen_png = Vec::new();
    let _ = PngEncoder::new(Cursor::new(&mut screen_png)).write_image(&img, pw, ph, image::ExtendedColorType::Rgba8);

    DemoBundle {
        status: DaemonStatus {
            version: env!("CARGO_PKG_VERSION").into(),
            protocol_version: PROTOCOL_VERSION,
            pid: 40012,
            user: "olo-agent-factory".into(),
            home: "/home/olo-agent-factory".into(),
            uptime_secs: 14_820,
            upgrade_hold_until: None,
            upgrade_hold_reason: None,
            trees: trees.len(),
            live_agents: 5,
            connected_users: presence.len(),
            monitor_heartbeat_ms: now,
        },
        profile: UserProfile {
            handle: "ben".into(),
            email: "ben@shiftup.ai".into(),
            display_name: "Ben".into(),
            active_tree: Some("shiftup-v2".into()),
            layout_mode: "split".into(),
            ..Default::default()
        },
        trees,
        agents,
        board,
        jobs,
        slots,
        pool,
        providers: vec![
            ProviderConfigInfo {
                cli: CliKind::Claude,
                display_name: "Claude Code".into(),
                supports_pool: true,
                use_token_pool: true,
                cli_available: true,
                direct_signed_in: true,
                direct_email: Some("ben@shiftup.ai".into()),
                direct_detail: Some("Direct host sign-in (Claude Code)".into()),
            },
            ProviderConfigInfo {
                cli: CliKind::Codex,
                display_name: "Codex".into(),
                supports_pool: true,
                use_token_pool: true,
                cli_available: true,
                direct_signed_in: true,
                direct_email: Some("ben@shiftup.ai".into()),
                direct_detail: Some("Direct host sign-in (Codex)".into()),
            },
            ProviderConfigInfo {
                cli: CliKind::Antigravity,
                display_name: "Antigravity".into(),
                supports_pool: false,
                use_token_pool: false,
                cli_available: true,
                direct_signed_in: true,
                direct_email: Some("ben@shiftup.ai".into()),
                direct_detail: Some("Direct host sign-in (outside Token Pool)".into()),
            },
            ProviderConfigInfo {
                cli: CliKind::Pi,
                display_name: "Pi".into(),
                supports_pool: true,
                use_token_pool: false,
                cli_available: true,
                direct_signed_in: true,
                direct_email: None,
                direct_detail: Some("local host endpoint".into()),
            },
        ],
        agy_auth: AgyAuthStatus {
            cli_available: true,
            signed_in: true,
            email: Some("ben@shiftup.ai".into()),
            auth_method: Some("consumer".into()),
            expires_at: None,
            detail: Some("Direct host sign-in (outside Token Pool)".into()),
        },
        vault: VaultSnapshot {
            tree_id: "shiftup-v2".into(),
            owner_handle: "lead".into(),
            scope_agent: None,
            items: vec![
                VaultItemSummary {
                    item_id: "vi-stripe".into(),
                    tree_id: "shiftup-v2".into(),
                    title: "Staging Stripe Dashboard".into(),
                    category: "LOGIN".into(),
                    url: Some("https://staging.shiftup.ai/billing".into()),
                    username: Some("qa@shiftup.ai".into()),
                    source_op_ref: Some("op://Work/Staging Stripe Dashboard".into()),
                    field_keys: vec!["username".into(), "password".into(), "totp".into()],
                    created_by: "ben".into(),
                    created_at: now - 3_600_000,
                    updated_at: now - 1_800_000,
                    active_grants: 1,
                },
                VaultItemSummary {
                    item_id: "vi-pg".into(),
                    tree_id: "shiftup-v2".into(),
                    title: "Staging Postgres Read-Only".into(),
                    category: "DATABASE".into(),
                    url: Some("postgres://staging-db.internal:5432".into()),
                    username: Some("ro_inspector".into()),
                    source_op_ref: Some("op://Engineering/Staging Postgres Read-Only".into()),
                    field_keys: vec!["username".into(), "password".into()],
                    created_by: "ben".into(),
                    created_at: now - 7_200_000,
                    updated_at: now - 7_200_000,
                    active_grants: 1,
                },
                VaultItemSummary {
                    item_id: "vi-gh".into(),
                    tree_id: "shiftup-v2".into(),
                    title: "GitHub Release Bot Token".into(),
                    category: "API_CREDENTIAL".into(),
                    url: Some("https://github.com/shiftup".into()),
                    username: Some("shiftup-ci-bot".into()),
                    source_op_ref: Some("op://Engineering/GitHub Release Bot Token".into()),
                    field_keys: vec!["username".into(), "token".into()],
                    created_by: "ben".into(),
                    created_at: now - 86_400_000,
                    updated_at: now - 86_400_000,
                    active_grants: 0,
                },
            ],
            grants: vec![
                VaultGrantInfo {
                    grant_id: "gr-qa01".into(),
                    tree_id: "shiftup-v2".into(),
                    item_id: "vi-stripe".into(),
                    item_title: "Staging Stripe Dashboard".into(),
                    grantee_handle: "qa-agy-01".into(),
                    granted_by: "lead".into(),
                    allowed_fields: vec!["username".into(), "password".into()],
                    granted_at: now - 360_000,
                    expires_at: Some(now + 1_440_000),
                    note: Some("Checkout QA on staging".into()),
                    synced_screens: vec!["scr-qa01".into()],
                },
                VaultGrantInfo {
                    grant_id: "gr-codex".into(),
                    tree_id: "shiftup-v2".into(),
                    item_id: "vi-pg".into(),
                    item_title: "Staging Postgres Read-Only".into(),
                    grantee_handle: "b-codex-04".into(),
                    granted_by: "lead".into(),
                    allowed_fields: vec!["username".into(), "password".into()],
                    granted_at: now - 300_000,
                    expires_at: Some(now + 3_300_000),
                    note: Some("Verify query plan migrations".into()),
                    synced_screens: Vec::new(),
                },
            ],
            lead_synced_screens: Vec::new(),
        },
        screens,
        presence,
        terminal_samples,
        screen_png,
    }
}
