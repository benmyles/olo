//! Wire RPC protocol between `olo-factory` desktop client, `of` CLI, and `olo-factoryd`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::{
    events::{
        AgyAuthStatus, AgyLoginSession, BoardEntry, BoardSection, EventKind, FactoryEvent, InboxItem, JobRecord, MessageEnvelope, PoolAccountInfo, PoolStatus, PresenceEntry, ProviderConfigInfo,
        QueuedNotification, RemoteScreenInfo, ScreenInputEvent, SendReceipt, SlotInfo, UserIdentity, UserProfile, VaultFieldPayload, VaultGrantInfo, VaultItemDetail, VaultItemSummary,
        VaultSecretValue, VaultSnapshot,
    },
    state::{AgentView, UsageStats, WaitState},
    types::{AgentManifest, CliKind, Effort, TreeManifest},
};

/// Result of a unified cross-CLI verb (`compact`, `set-effort`, `context`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VerbResult {
    pub supported: bool,
    pub applied: bool,
    pub message: String,
    #[serde(default)]
    pub effective_effort: Option<Effort>,
    #[serde(default)]
    pub context_before: Option<UsageStats>,
    #[serde(default)]
    pub context_after: Option<UsageStats>,
}

/// Target selector for `of send`, `of tree up`, `of tree drain`, etc.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetSelector {
    pub tree_id: String,
    #[serde(default)]
    pub handles: Vec<String>,
    #[serde(default)]
    pub tag: Option<String>,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub provider_account: Option<String>,
    #[serde(default)]
    pub parent_handle: Option<String>,
}

/// Summary of a project tree on the host.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TreeSummary {
    pub tree_id: String,
    pub name: String,
    pub root_cwd: String,
    #[serde(default)]
    pub owner_role_handle: Option<String>,
    pub total_agents: usize,
    pub live_agents: usize,
    pub attention_count: usize,
}

/// Daemon status & hold info.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonStatus {
    pub version: String,
    pub protocol_version: u32,
    pub pid: u32,
    pub user: String,
    pub home: String,
    pub uptime_secs: u64,
    #[serde(default)]
    pub upgrade_hold_until: Option<i64>,
    #[serde(default)]
    pub upgrade_hold_reason: Option<String>,
    pub trees: usize,
    pub live_agents: usize,
    pub connected_users: usize,
    #[serde(default)]
    pub monitor_heartbeat_ms: i64,
}

/// Caller context sent by `of` or `olo-factory` on every request so the daemon
/// can enforce fork read-only guards and attribute actions accurately.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallerContext {
    #[serde(default)]
    pub user: Option<UserIdentity>,
    /// Live harness session ID inspected by `of` from the calling process/harness.
    #[serde(default)]
    pub harness_session_id: Option<String>,
    /// Hint from `OLO_FACTORY_AGENT` (always cross-checked against live lineage).
    #[serde(default)]
    pub agent_hint: Option<String>,
    #[serde(default)]
    pub tree_hint: Option<String>,
    #[serde(default)]
    pub pid: Option<u32>,
    /// Peer PID read from kernel `SO_PEERCRED` on the Unix socket (never trusted from client JSON).
    #[serde(default)]
    pub peer_pid: Option<u32>,
    /// Peer UID read from kernel `SO_PEERCRED` on the Unix socket.
    #[serde(default)]
    pub peer_uid: Option<u32>,
    /// True when `peer_pid`/`peer_uid` were stamped by the daemon's Unix listener.
    #[serde(default)]
    pub verified_from_socket: bool,
    /// Optional per-screen vault token supplied by `<screen_dir>/bin/op`.
    #[serde(default)]
    pub screen_token: Option<String>,
}

/// RPC request frame (`olo-factory` / `of` → `olo-factoryd`).
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "method", content = "params", rename_all = "snake_case")]
pub enum Request {
    /// Handshake identifying client/user and returning initial state & queued notifications.
    Hello {
        protocol_version: u32,
        client_name: String,
        user: UserIdentity,
    },
    DaemonStatus,
    DaemonHold {
        until_epoch_ms: Option<i64>,
        reason: Option<String>,
    },
    /// Resolve which logical agent owns a live harness session ID (replaces stale env vars).
    WhoAmI {
        harness_session_id: Option<String>,
        pid: Option<u32>,
        agent_hint: Option<String>,
    },

    // --- Trees & Manifests ---
    TreeList,
    TreeCreate {
        manifest: TreeManifest,
    },
    TreeGet {
        tree_id: String,
    },
    TreeExport {
        tree_id: String,
    },
    TreeUp {
        tree_id: String,
        #[serde(default)]
        tag: Option<String>,
        #[serde(default)]
        stagger_ms: Option<u64>,
    },
    TreeAdopt {
        tree_id: String,
        new_owner_handle: String,
        #[serde(default)]
        from_fork: bool,
    },
    TreeDrain {
        selector: TargetSelector,
        #[serde(default)]
        pause_only: bool,
        #[serde(default)]
        timeout_secs: u64,
        #[serde(default)]
        message: Option<String>,
    },
    TreeRestore {
        selector: TargetSelector,
        #[serde(default)]
        swap_account: BTreeMap<String, String>,
        #[serde(default)]
        stagger_ms: Option<u64>,
        #[serde(default)]
        message: Option<String>,
    },

    // --- Agents ---
    AgentList {
        #[serde(default)]
        tree_id: Option<String>,
        #[serde(default)]
        tag: Option<String>,
    },
    AgentUpsert {
        manifest: AgentManifest,
        #[serde(default)]
        start_now: bool,
    },
    AgentStart {
        tree_id: String,
        handle: String,
    },
    AgentStop {
        tree_id: String,
        handle: String,
        #[serde(default)]
        tree_subtree: bool,
    },
    AgentPrune {
        tree_id: String,
        handle: String,
    },
    AgentFork {
        tree_id: String,
        handle: String,
        new_handle: Option<String>,
    },
    AgentRead {
        tree_id: String,
        handle: String,
        #[serde(default)]
        lines: usize,
        #[serde(default)]
        raw: bool,
    },
    AgentAckDrain {
        tree_id: String,
        handle: String,
    },
    AgentSetWaitState {
        tree_id: String,
        handle: String,
        wait_state: WaitState,
    },
    AgentSetStatusNote {
        tree_id: String,
        handle: String,
        note: Option<String>,
    },
    /// Toggle Rex-style Auto Approve, Keep It Going, or Full Permissions on any agent.
    AgentSetAssist {
        tree_id: String,
        handle: String,
        #[serde(default)]
        auto_approve: Option<bool>,
        #[serde(default)]
        keep_going: Option<bool>,
        #[serde(default)]
        full_permissions: Option<bool>,
        #[serde(default)]
        allow_sudo: Option<bool>,
        #[serde(default)]
        keep_going_message: Option<String>,
    },
    /// Import an existing harness session into an agent manifest and prepare verified resume.
    SessionImport {
        tree_id: String,
        handle: String,
        cli: CliKind,
        source_home: String,
        conversation_id: String,
        source_cwd: String,
        target_cwd: Option<String>,
    },

    // --- Messaging, Inbox & Approvals ---
    Send {
        selector: TargetSelector,
        text: String,
        envelope: MessageEnvelope,
        #[serde(default)]
        pin: bool,
    },
    Tell {
        target_tree: String,
        target_handle: String,
        #[serde(default)]
        target_session_id: Option<String>,
        text: String,
        envelope: MessageEnvelope,
    },
    InboxList {
        tree_id: String,
        handle: String,
        #[serde(default)]
        pinned_only: bool,
    },
    InboxUnpin {
        tree_id: String,
        handle: String,
        item_id: String,
    },
    Approve {
        tree_id: String,
        handle: String,
        approval_id: String,
        choice_index: usize,
        /// Must be true to select `--session` or any permission-mode-changing option.
        #[serde(default)]
        allow_mode_change: bool,
        #[serde(default)]
        reason: Option<String>,
    },
    AnswerQuestion {
        tree_id: String,
        handle: String,
        question_id: String,
        answer: String,
    },
    SlowMenuAction {
        tree_id: String,
        handle: String,
        keep_waiting: bool,
    },
    /// Send a single named key (`enter`, `esc`, `shift-left`, `y`, `2`, `ctrl-c`, ...) to a live agent.
    /// Authorized for tree lead and human operator only.
    SendKey {
        tree_id: String,
        handle: String,
        key: String,
    },

    // --- Unified Verbs ---
    VerbCompact {
        tree_id: String,
        handle: String,
    },
    VerbSetEffort {
        tree_id: String,
        handle: String,
        effort: Effort,
    },
    VerbContext {
        tree_id: String,
        handle: String,
    },

    // --- Durable Event Watch ---
    Watch {
        tree_id: String,
        #[serde(default)]
        since: Option<u64>,
        #[serde(default)]
        role_cursor: Option<String>,
        #[serde(default)]
        kinds: Vec<EventKind>,
        #[serde(default)]
        timeout_secs: u64,
        #[serde(default)]
        limit: usize,
        /// Explicit cursor acknowledgement sequence (`of watch --ack SEQ`).
        #[serde(default)]
        ack_seq: Option<u64>,
        /// Optional legacy auto-advance mode when caller explicitly opts in.
        #[serde(default)]
        auto_ack: bool,
    },

    // --- Daemon Job Runner & Counted Resource Slots ---
    JobRun {
        tree_id: String,
        name: String,
        command: Vec<String>,
        cwd: String,
        #[serde(default)]
        lock_name: Option<String>,
        #[serde(default)]
        slot_name: Option<String>,
        #[serde(default)]
        output_path: Option<String>,
        #[serde(default)]
        retry_on_capacity: bool,
    },
    JobList {
        tree_id: String,
    },
    JobCancel {
        job_id: String,
    },
    JobWait {
        job_id: String,
        #[serde(default)]
        timeout_secs: u64,
    },
    SlotConfigure {
        name: String,
        capacity: u32,
    },
    SlotList,
    SlotAcquire {
        name: String,
        holder: String,
        #[serde(default)]
        timeout_secs: u64,
    },
    SlotRelease {
        name: String,
        holder: String,
    },

    // --- Tree Status Board ---
    BoardGet {
        tree_id: String,
    },
    BoardAdd {
        tree_id: String,
        section: BoardSection,
        text: String,
        owner: Option<String>,
    },
    BoardRemove {
        tree_id: String,
        entry_id: String,
    },

    // --- Multi-User Profiles, Presence & Notifications ---
    ProfileGet {
        handle: String,
    },
    ProfileSave {
        profile: UserProfile,
    },
    PresenceUpdate {
        focused_agent: Option<String>,
    },
    PresenceList,
    NotificationsDrain {
        user_handle: String,
    },

    // --- PTY Control & Screen Secrets ---
    PtyAttach {
        tree_id: String,
        handle: String,
        cols: u16,
        rows: u16,
    },
    PtyInput {
        tree_id: String,
        handle: String,
        bytes: Vec<u8>,
    },
    PtyResize {
        tree_id: String,
        handle: String,
        cols: u16,
        rows: u16,
        cell_w: u16,
        cell_h: u16,
    },
    /// Inject a secret into an Agent Screen without ever returning plaintext to the agent.
    ScreenPasteSecret {
        tree_id: String,
        handle: String,
        screen_id: String,
        op_ref: String,
        /// Secret bytes provided by the connected user's local `op` bridge (never logged or returned to agent).
        #[serde(default)]
        secret_value: Option<String>,
    },

    // --- Remote Host Token Pool Management (all client platforms) ---
    PoolStatus,
    PoolAccountUpsert {
        account: PoolAccountInfo,
        /// Optional secret credential or `op://` reference stored owner-only on host.
        #[serde(default)]
        credential: Option<String>,
    },
    PoolAccountSetEnabled {
        account_id: String,
        enabled: bool,
    },
    PoolAccountRemove {
        account_id: String,
    },

    // --- Remote Host Agent Screens Viewing & Management (all client platforms) ---
    ScreenList,
    ScreenCreate {
        name: String,
        width: u32,
        height: u32,
        #[serde(default)]
        assign_agent: Option<String>,
        #[serde(default)]
        initial_command: Option<Vec<String>>,
    },
    ScreenStop {
        screen_id: String,
    },
    ScreenAssign {
        screen_id: String,
        agent_handle: Option<String>,
    },
    ScreenSnapshot {
        screen_id: String,
    },
    ScreenInput {
        screen_id: String,
        event: ScreenInputEvent,
    },

    // --- Per-Harness Provider Pool Mode & Direct Sign-In (`claude`, `codex`, `agy`, `pi`) ---
    ProviderList,
    ProviderSetPoolEnabled {
        cli: CliKind,
        enabled: bool,
    },
    ProviderLoginStart {
        cli: CliKind,
    },
    AgyAuthStatus,
    AgyLoginStart,
    AgyLoginPoll {
        login_id: String,
    },
    AgyLoginSubmitCode {
        login_id: String,
        code: String,
    },
    AgyLoginCancel {
        login_id: String,
    },

    // --- Scoped Lead & Subagent Passwords Vaults (with automatic Agent Screen flow) ---
    VaultList {
        tree_id: String,
        #[serde(default)]
        agent_handle: Option<String>,
    },
    VaultImport {
        tree_id: String,
        title: String,
        category: String,
        #[serde(default)]
        url: Option<String>,
        #[serde(default)]
        username: Option<String>,
        #[serde(default)]
        source_op_ref: Option<String>,
        fields: Vec<VaultFieldPayload>,
    },
    VaultRemove {
        tree_id: String,
        item_id: String,
    },
    VaultGrant {
        tree_id: String,
        item_id: String,
        grantee_handle: String,
        #[serde(default)]
        ttl_secs: Option<u64>,
        #[serde(default)]
        allowed_fields: Vec<String>,
        #[serde(default)]
        note: Option<String>,
    },
    VaultRevoke {
        tree_id: String,
        grant_id: String,
    },
    VaultRead {
        tree_id: String,
        item_id: String,
        #[serde(default)]
        field: Option<String>,
        #[serde(default)]
        screen_id: Option<String>,
        #[serde(default)]
        screen_token: Option<String>,
    },
    ScreenVaultList {
        screen_id: String,
    },
    ScreenVaultFill {
        screen_id: String,
        item_id: String,
        field: String,
    },
}

/// Envelope wrapping every RPC call with caller metadata.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RpcEnvelope {
    pub id: u64,
    #[serde(default)]
    pub caller: CallerContext,
    pub request: Request,
}

/// RPC response payload (`olo-factoryd` → `olo-factory` / `of`).
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum ResponseData {
    Ok,
    Hello {
        status: DaemonStatus,
        profile: UserProfile,
        trees: Vec<TreeSummary>,
        presence: Vec<PresenceEntry>,
        queued_notifications: Vec<QueuedNotification>,
    },
    DaemonStatus(DaemonStatus),
    WhoAmI {
        agent: Option<AgentView>,
        is_fork: bool,
        read_only: bool,
    },
    Trees(Vec<TreeSummary>),
    TreeManifest(TreeManifest),
    Agents(Vec<AgentView>),
    Agent(AgentView),
    ReadOutput {
        handle: String,
        text: String,
        redacted: bool,
    },
    Receipts(Vec<SendReceipt>),
    Inbox(Vec<InboxItem>),
    Verb(VerbResult),
    Events {
        cursor: u64,
        standing_boxes: Vec<AgentView>,
        #[serde(default)]
        waiting_for_lead: Vec<AgentView>,
        events: Vec<FactoryEvent>,
    },
    Job(JobRecord),
    Jobs(Vec<JobRecord>),
    Slots(Vec<SlotInfo>),
    SlotHeld {
        name: String,
        holder: String,
    },
    Board(Vec<BoardEntry>),
    Profile(UserProfile),
    Presence(Vec<PresenceEntry>),
    Notifications(Vec<QueuedNotification>),
    PtyAttached {
        pty_id: String,
        /// Initial lossless GHOSTSNP or ANSI screen replay bytes.
        snapshot: Vec<u8>,
        cols: u16,
        rows: u16,
    },
    ScreenSecretPasted {
        screen_id: String,
        pasted_into: String,
    },
    PoolStatus(PoolStatus),
    Screens(Vec<RemoteScreenInfo>),
    Screen(RemoteScreenInfo),
    ScreenFrame {
        screen_id: String,
        width: u32,
        height: u32,
        /// PNG-encoded frame for efficient cross-platform transfer & display.
        png_bytes: Vec<u8>,
    },
    AgyAuthStatus(AgyAuthStatus),
    AgyLoginSession(AgyLoginSession),
    Providers(Vec<ProviderConfigInfo>),
    VaultSnapshot(VaultSnapshot),
    VaultItem(VaultItemSummary),
    VaultGrant(VaultGrantInfo),
    VaultSecret(VaultSecretValue),
    VaultItemDetail(VaultItemDetail),
}

/// Top-level RPC reply frame.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RpcReply {
    pub id: u64,
    pub ok: bool,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub error_code: Option<String>,
    #[serde(default)]
    pub data: Option<ResponseData>,
}

impl RpcReply {
    pub fn ok(id: u64, data: ResponseData) -> Self {
        Self { id, ok: true, error: None, error_code: None, data: Some(data) }
    }

    pub fn err(id: u64, code: impl Into<String>, message: impl Into<String>) -> Self {
        Self { id, ok: false, error: Some(message.into()), error_code: Some(code.into()), data: None }
    }
}

/// Real-time server push frame sent over subscribed QUIC / Unix streams.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "push", content = "data", rename_all = "snake_case")]
pub enum ServerPush {
    Event(FactoryEvent),
    AgentUpdated(AgentView),
    PresenceUpdated(Vec<PresenceEntry>),
    BoardUpdated { tree_id: String, entries: Vec<BoardEntry> },
    PtyOutput { tree_id: String, handle: String, bytes: Vec<u8> },
    PtySnapshot { tree_id: String, handle: String, snapshot: Vec<u8> },
    PtyExited { tree_id: String, handle: String, code: i32 },
    ScreenFrame { screen_id: String, width: u32, height: u32, png_bytes: Vec<u8> },
    PoolUpdated(PoolStatus),
    ProvidersUpdated(Vec<ProviderConfigInfo>),
    ScreensUpdated(Vec<RemoteScreenInfo>),
    VaultUpdated(VaultSnapshot),
    Notification(QueuedNotification),
}
