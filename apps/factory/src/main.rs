//! Olo Agent Factory — cross-platform multi-user desktop client for persistent
//! agent fleets (`claude`, `codex`, `agy`, `pi`), daemon-owned jobs & counted
//! resource slots, remote Host Token Pool management, and remote Host Agent
//! Screens viewing & interaction.
//!
//! Runs natively on Olo Desktop AND as a zero-dependency standalone binary on
//! any Linux Wayland x86_64 desktop or macOS ARM64 (with bundled Noto Sans/Mono
//! fonts, SVG icons, `libghostty-vt`, and `op` CLI SSH key lookup).

mod agy_login_dialog;
mod assets;
mod config;
mod demo;
mod host_dialog;
mod host_setup;
mod host_wizard;
mod launch_lead_dialog;
mod terminal_view;
mod transport;
mod vault_import_dialog;

use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;
use std::sync::Arc;

use olo_factory_proto::{
    AgentState, AgentView, AgyAuthStatus, AuthLevel, BoardEntry, BoardSection, CliKind, DaemonStatus, Effort, JobRecord, JobStatus, MessageEnvelope, PoolAccountInfo, PoolStatus, PresenceEntry,
    ProviderConfigInfo, RemoteScreenInfo, Request, ResponseData, ScreenInputEvent, ServerPush, SlotInfo, TargetSelector, TreeSummary, UserIdentity, UserProfile, VaultGrantInfo, VaultItemSummary,
    VaultSnapshot,
};
use olo_kit::{
    Bounds, Child, Corners, Cx, Element, FontWeight, Hsla, InteractiveElement as _, IntoElement, Menu, MenuBar, MouseButton, Painter, ParentElement as _, PathBuilder, Pixels, RenderImage,
    ScrollHandle, SharedString, Styled as _, View, WindowOptions, canvas, div, fill, icons, metrics as m, open_window, point, px, size, style, theme,
    widgets::{
        ArrowButton, Button, Cell, CheckBox, Column, ColumnListView, Front, Light, ListModel, MenuField, Panes, ScrollView, SidePane, StringView, TabView, TextControl, TextField, TextFieldEvent,
        button_row, level_bar, light, side_divider_within,
    },
};
use olo_theme::{Rgba, ThemeMode};
use serde::{Deserialize, Serialize};

use crate::agy_login_dialog::AgyLoginDialog;
use crate::config::{ClientConfig, HostEntry, LocalUserConfig, SshAuth, load_config, save_config};
use crate::host_dialog::ManageHostsDialog;
use crate::host_wizard::{HostDeprovisionWizard, HostSetupWizard};
use crate::launch_lead_dialog::LaunchLeadDialog;
use crate::terminal_view::TerminalView;
use crate::transport::FactoryConn;
use crate::vault_import_dialog::VaultImportDialog;

const APP_ID: &str = "olo.factory";
const MIN_WIDTH: f32 = 346.0;
const MIN_HEIGHT: f32 = 220.0;
const SIDEBAR_DEFAULT: f32 = 256.0;
const SIDEBAR_MIN: f32 = 204.0;
const REST_MIN: f32 = 470.0;
const GUTTER: f32 = 20.0;
const AMBER_WARN: Rgba = [0xE3, 0xA0, 0x08, 0xFF];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum MainTab {
    #[default]
    Agent,
    Board,
    Vault,
    TokenPool,
    Screens,
}

impl MainTab {
    const ALL: [MainTab; 5] = [MainTab::Agent, MainTab::Board, MainTab::Vault, MainTab::TokenPool, MainTab::Screens];

    fn index(self) -> usize {
        match self {
            Self::Agent => 0,
            Self::Board => 1,
            Self::Vault => 2,
            Self::TokenPool => 3,
            Self::Screens => 4,
        }
    }

    fn from_index(i: usize) -> Self {
        Self::ALL.get(i).copied().unwrap_or(Self::Agent)
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct SavedWindowState {
    host_id: Option<String>,
    tree_id: Option<String>,
    agent_handle: Option<String>,
    tab: MainTab,
    sidebar_width: Option<f32>,
    sidebar_collapsed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InlineSheet {
    None,
    PasteSecret,
    AddPoolAccount,
    NewScreen,
    ShareVaultItem,
    FillScreenVault,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ConfirmAction {
    RemoveVaultItem { item_id: String, title: String, grant_count: usize },
    RevokeVaultGrant { grant_id: String, item_title: String, grantee: String },
    RemovePoolAccount { account_id: String, label: String },
    StopScreen { screen_id: String, name: String },
}

#[derive(Clone)]
enum Msg {
    SelectHost(usize),
    SelectTree(usize),
    SelectAgentRow,
    SelectTab(usize),
    PaneMoved,
    ShowSidebar,
    OpenManageHosts,
    OpenSetupWizard(bool),
    OpenDeprovisionWizard,
    HostsUpdated(Vec<HostEntry>, Option<String>, LocalUserConfig, bool),
    HostSaved(HostEntry, LocalUserConfig),
    HostDeprovisioned(String),
    OpenProviderLoginDialog(CliKind),
    ProviderAuthUpdated(CliKind, AgyAuthStatus),
    SetProviderPool(CliKind, bool),
    OpenLaunchLeadDialog,
    LeadLaunched(Box<AgentView>),
    ToggleAgentAutoApprove(bool),
    ToggleAgentKeepGoing(bool),
    ToggleAgentFullPermissions(bool),
    OpenVaultImportDialog,
    VaultItemImported(VaultItemSummary),
    SelectVaultItem(String),
    SelectVaultGrant(String),
    RemoveSelectedVaultItem,
    RevokeSelectedVaultGrant,
    SelectShareGrantee(usize),
    SelectShareTtl(usize),
    SelectFillVaultItem(usize),
    SelectFillVaultField(usize),
    Connected(Result<ConnectedPayload, String>),
    Refreshed(Result<FullSnapshot, String>),
    ActionResult(Result<String, String>),
    Push(ServerPush),
    PtyBytes(Vec<u8>),
    PtyResized(u16, u16),
    PromptChanged,
    BoardInputChanged,
    SendPrompt,
    SelectEnvelope(usize),
    TogglePin(bool),
    ApproveChoice(String, usize, bool),
    StartAgent,
    StopAgent,
    ForkAgent,
    CompactAgent,
    AdoptFork,
    SetEffort(Effort),
    AddBoardEntry,
    SelectBoardEntry(String),
    CompleteSelectedBoardEntry,
    RemoveBoardEntry(String),
    SelectBoardSection(usize),
    SelectPoolRow,
    TogglePoolAccount,
    RemovePoolAccount,
    SelectScreenRow,
    ScreenFrameLoaded(String, Vec<u8>),
    ScreenClick(f32, f32),
    RefreshScreen,
    StopSelectedScreen,
    OpenSheet(InlineSheet),
    CloseSheet,
    SubmitSheet,
    CancelConfirm,
    ExecuteConfirm,
    RetryConnect,
    ToggleStandaloneTheme(ThemeMode),
}

#[derive(Clone)]
struct ConnectedPayload {
    host_id: String,
    conn: Arc<FactoryConn>,
    status: DaemonStatus,
    profile: UserProfile,
    snapshot: FullSnapshot,
}

#[derive(Clone)]
struct FullSnapshot {
    trees: Vec<TreeSummary>,
    agents: Vec<AgentView>,
    board: Vec<BoardEntry>,
    jobs: Vec<JobRecord>,
    slots: Vec<SlotInfo>,
    pool: PoolStatus,
    providers: Vec<ProviderConfigInfo>,
    agy_auth: AgyAuthStatus,
    vault: VaultSnapshot,
    screens: Vec<RemoteScreenInfo>,
    presence: Vec<PresenceEntry>,
    active_tree: Option<String>,
}

struct DecodedFrame {
    screen_id: String,
    width: u32,
    height: u32,
    image: Arc<RenderImage>,
}

struct FactoryApp {
    demo_mode: bool,
    standalone: bool,
    standalone_csd: bool,
    config: ClientConfig,
    conn: Option<Arc<FactoryConn>>,
    connected_host_id: Option<String>,
    connecting: bool,
    connection_error: Option<String>,
    toast: Option<(String, bool)>,
    last_updated: String,

    status: Option<DaemonStatus>,
    profile: Option<UserProfile>,
    trees: Vec<TreeSummary>,
    active_tree: Option<String>,
    agents: Vec<AgentView>,
    selected_agent: Option<String>,
    board: Vec<BoardEntry>,
    selected_board_entry: Option<String>,
    jobs: Vec<JobRecord>,
    slots: Vec<SlotInfo>,
    pool: PoolStatus,
    providers: Vec<ProviderConfigInfo>,
    agy_auth: AgyAuthStatus,
    vault: VaultSnapshot,
    screens: Vec<RemoteScreenInfo>,
    presence: Vec<PresenceEntry>,

    tab: MainTab,
    side_pane: SidePane,
    agent_list: ListModel,
    job_list: ListModel,
    pool_list: ListModel,
    screen_list: ListModel,
    board_scroll: ScrollHandle,
    vault_items_scroll: ScrollHandle,
    vault_grants_scroll: ScrollHandle,
    selected_vault_item: Option<String>,
    selected_vault_grant: Option<String>,
    share_grantee_idx: usize,
    share_ttl_idx: usize,
    fill_vault_item_idx: usize,
    fill_vault_field_idx: usize,

    terminal: Child<TerminalView>,
    demo_terminals: HashMap<String, String>,

    prompt_field: Child<TextField>,
    envelope_idx: usize,
    pin_message: bool,

    board_field: Child<TextField>,
    board_section_idx: usize,

    sheet: InlineSheet,
    pending_confirm: Option<ConfirmAction>,
    sheet_field_a: Child<TextField>,
    sheet_field_b: Child<TextField>,

    screen_frame: Option<DecodedFrame>,
    screen_draw_bounds: std::cell::Cell<Option<Bounds<Pixels>>>,
}

impl FactoryApp {
    fn new(saved: Option<SavedWindowState>, cx: &mut Cx<Self>) -> Self {
        let demo_mode = std::env::var("OLO_FACTORY_DEMO").ok().as_deref() == Some("1");
        let standalone = theme::is_standalone();
        let config = load_config();

        let saved_tab = saved.as_ref().map(|s| s.tab).unwrap_or(MainTab::Agent);
        let side_pane = SidePane::new(SIDEBAR_DEFAULT, SIDEBAR_MIN).first(Front::Rest).restored(saved.as_ref().and_then(|s| s.sidebar_width), saved.as_ref().is_some_and(|s| s.sidebar_collapsed));

        let view_ref_in = cx.view_ref();
        let on_input: terminal_view::OnInput = Rc::new(move |bytes, wcx| {
            view_ref_in.send(wcx, Msg::PtyBytes(bytes));
        });
        let view_ref_sz = cx.view_ref();
        let on_resize: terminal_view::OnResize = Rc::new(move |cols, rows, wcx| {
            view_ref_sz.send(wcx, Msg::PtyResized(cols, rows));
        });
        let terminal = cx.new_view(move |_| TerminalView::new(Some(on_input), Some(on_resize)));

        let prompt_field = cx.new_view(|_| TextField::new().name("Prompt").hint("Send message to selected agent…"));
        cx.subscribe(&prompt_field, |this, ev: &TextFieldEvent, cx| match ev {
            TextFieldEvent::Entered => this.message(Msg::SendPrompt, cx),
            TextFieldEvent::Changed | TextFieldEvent::Typed(_) => this.message(Msg::PromptChanged, cx),
        });

        let board_field = cx.new_view(|_| TextField::new().name("Board Entry").hint("Add item…"));
        cx.subscribe(&board_field, |this, ev: &TextFieldEvent, cx| match ev {
            TextFieldEvent::Entered => this.message(Msg::AddBoardEntry, cx),
            TextFieldEvent::Changed | TextFieldEvent::Typed(_) => this.message(Msg::BoardInputChanged, cx),
        });

        let sheet_field_a = cx.new_view(|_| TextField::new().name("Field A").hint(""));
        let sheet_field_b = cx.new_view(|_| TextField::new().name("Field B").hint(""));
        cx.subscribe(&sheet_field_a, |this, ev: &TextFieldEvent, cx| {
            if matches!(ev, TextFieldEvent::Entered) {
                this.message(Msg::SubmitSheet, cx);
            }
        });
        cx.subscribe(&sheet_field_b, |this, ev: &TextFieldEvent, cx| {
            if matches!(ev, TextFieldEvent::Entered) {
                this.message(Msg::SubmitSheet, cx);
            }
        });

        let standalone_csd = needs_standalone_csd(standalone);
        let mut app = Self {
            demo_mode,
            standalone,
            standalone_csd,
            config,
            conn: None,
            connected_host_id: None,
            connecting: false,
            connection_error: None,
            toast: None,
            last_updated: String::new(),
            status: None,
            profile: None,
            trees: Vec::new(),
            active_tree: saved.as_ref().and_then(|s| s.tree_id.clone()),
            agents: Vec::new(),
            selected_agent: saved.as_ref().and_then(|s| s.agent_handle.clone()),
            board: Vec::new(),
            selected_board_entry: None,
            jobs: Vec::new(),
            slots: Vec::new(),
            pool: PoolStatus::default(),
            providers: Vec::new(),
            agy_auth: AgyAuthStatus::default(),
            vault: VaultSnapshot::default(),
            screens: Vec::new(),
            presence: Vec::new(),
            tab: saved_tab,
            side_pane,
            agent_list: ListModel::new(false),
            job_list: ListModel::new(false),
            pool_list: ListModel::new(false),
            screen_list: ListModel::new(false),
            board_scroll: ScrollHandle::new(),
            vault_items_scroll: ScrollHandle::new(),
            vault_grants_scroll: ScrollHandle::new(),
            selected_vault_item: None,
            selected_vault_grant: None,
            share_grantee_idx: 0,
            share_ttl_idx: 1,
            fill_vault_item_idx: 0,
            fill_vault_field_idx: 1,
            terminal,
            demo_terminals: HashMap::new(),
            prompt_field,
            envelope_idx: 0,
            pin_message: false,
            board_field,
            board_section_idx: 0,
            sheet: InlineSheet::None,
            pending_confirm: None,
            sheet_field_a,
            sheet_field_b,
            screen_frame: None,
            screen_draw_bounds: std::cell::Cell::new(None),
        };

        let cli_args: Vec<String> = std::env::args().skip(1).collect();
        if let Some(arg_tab) = cli_args.windows(2).find(|w| w[0] == "--tab").map(|w| w[1].as_str()) {
            app.tab = match arg_tab {
                "board" | "status" => MainTab::Board,
                "vault" | "passwords" => MainTab::Vault,
                "pool" | "token-pool" | "providers" => MainTab::TokenPool,
                "screens" | "agent-screens" => MainTab::Screens,
                _ => MainTab::Agent,
            };
        }
        if let Some(arg_agent) = cli_args.windows(2).find(|w| w[0] == "--agent").map(|w| w[1].clone()) {
            app.selected_agent = Some(arg_agent);
        }

        let demo_empty = std::env::var("OLO_FACTORY_DEMO_EMPTY").ok().as_deref() == Some("1") || cli_args.iter().any(|a| a == "--demo-empty");
        if demo_mode {
            if demo_empty {
                app.load_demo_empty();
            } else {
                app.load_demo(cx);
            }
            if cli_args.iter().any(|a| a == "--agy-login") {
                let vr = cx.view_ref();
                cx.on_next_frame(move |wcx| vr.send(wcx, Msg::OpenProviderLoginDialog(CliKind::Antigravity)));
            } else if cli_args.iter().any(|a| a == "--launch-lead") {
                let vr = cx.view_ref();
                cx.on_next_frame(move |wcx| vr.send(wcx, Msg::OpenLaunchLeadDialog));
            } else if cli_args.iter().any(|a| a == "--manage-hosts") {
                let vr = cx.view_ref();
                cx.on_next_frame(move |wcx| vr.send(wcx, Msg::OpenManageHosts));
            } else if let Some(stage) = cli_args.iter().find_map(|a| a.strip_prefix("--demo-dialog=")).map(str::to_owned) {
                let hosts = app.config.hosts.clone();
                let active = app.config.active_host_id.clone();
                let connected = app.connected_host_id.clone();
                let user = app.config.user.clone();
                let messenger = cx.messenger();
                cx.on_next_frame(move |_| {
                    if stage.starts_with("manage-hosts-") {
                        ManageHostsDialog::open_demo_stage(
                            &stage,
                            hosts.clone(),
                            active.clone(),
                            connected.clone(),
                            user.clone(),
                            Arc::new(move |h, a, u, r| {
                                messenger.send(Msg::HostsUpdated(h, a, u, r));
                            }),
                        );
                    } else if stage.starts_with("deprovision-") {
                        HostDeprovisionWizard::open_demo_stage(
                            &stage,
                            Arc::new(move |id| {
                                messenger.send(Msg::HostDeprovisioned(id));
                            }),
                        );
                    } else {
                        HostSetupWizard::open_demo_stage(
                            &stage,
                            user.clone(),
                            Arc::new(move |h, u| {
                                messenger.send(Msg::HostSaved(h, u));
                            }),
                        );
                    }
                });
            } else if cli_args.iter().any(|a| a == "--confirm-remove")
                && let Some(it) = app.vault.items.first().cloned()
            {
                app.pending_confirm = Some(ConfirmAction::RemoveVaultItem { item_id: it.item_id, title: it.title, grant_count: it.active_grants });
            }
        } else {
            let target_host = saved.and_then(|s| s.host_id).or_else(|| app.config.active_host_id.clone()).or_else(|| app.config.hosts.first().map(|h| h.id.clone()));
            if let Some(hid) = target_host {
                app.connect_host(&hid, cx);
            }
        }

        app
    }

    fn is_disconnected(&self) -> bool {
        !self.demo_mode && self.conn.is_none() && !self.connecting
    }

    fn load_demo_empty(&mut self) {
        let bundle = demo::build_demo();
        let mut st = bundle.status;
        st.trees = 0;
        st.live_agents = 0;
        self.status = Some(st);
        self.profile = Some(bundle.profile);
        self.trees = Vec::new();
        self.active_tree = None;
        self.agents = Vec::new();
        self.selected_agent = None;
        self.board = Vec::new();
        self.jobs = Vec::new();
        self.slots = Vec::new();
        self.pool = PoolStatus { running: true, listen_addr: "127.0.0.1:17921".into(), total_requests_hour: 0, total_tokens_today: 0, accounts: Vec::new() };
        self.providers = bundle.providers;
        self.agy_auth = bundle.agy_auth;
        self.vault = VaultSnapshot { tree_id: String::new(), owner_handle: "lead".into(), scope_agent: None, items: Vec::new(), grants: Vec::new(), lead_synced_screens: Vec::new() };
        self.screens = Vec::new();
        self.presence = bundle.presence.into_iter().take(1).collect();
        self.last_updated = current_hhmm();
        self.connected_host_id = self.config.hosts.first().map(|h| h.id.clone());
    }

    fn load_demo(&mut self, cx: &mut Cx<Self>) {
        let bundle = demo::build_demo();
        self.status = Some(bundle.status);
        self.profile = Some(bundle.profile);
        self.trees = bundle.trees;
        self.active_tree = Some("shiftup-v2".into());
        self.agents = bundle.agents;
        self.board = bundle.board;
        self.jobs = bundle.jobs;
        self.slots = bundle.slots;
        self.pool = bundle.pool;
        self.providers = bundle.providers;
        self.agy_auth = bundle.agy_auth;
        self.vault = bundle.vault;
        self.selected_vault_item = self.vault.items.first().map(|i| i.item_id.clone());
        self.selected_vault_grant = self.vault.grants.first().map(|g| g.grant_id.clone());
        self.selected_board_entry = self.board.first().map(|e| e.id.clone());
        self.last_updated = current_hhmm();
        self.screens = bundle.screens;
        self.presence = bundle.presence;
        self.demo_terminals = bundle.terminal_samples.into_iter().collect();
        self.config.hosts = vec![
            HostEntry {
                id: "shiftup-ovh".into(),
                label: "shiftup-rex-server-ovh".into(),
                address: "olo-agent-factory@15.204.241.82".into(),
                ssh_key_op_ref: None,
                ssh_auth: SshAuth::Auto,
                socket_path: None,
                admin_address: Some("ben@15.204.241.82".into()),
                setup_mode: Some("dedicated".into()),
            },
            HostEntry {
                id: "local".into(),
                label: "This Computer".into(),
                address: "local".into(),
                ssh_key_op_ref: None,
                ssh_auth: SshAuth::Auto,
                socket_path: None,
                admin_address: None,
                setup_mode: Some("login_user".into()),
            },
        ];
        self.config.user = LocalUserConfig { handle: "ben".into(), email: "ben@shiftup.ai".into(), display_name: "Ben".into() };
        self.config.active_host_id = Some("shiftup-ovh".into());
        self.connected_host_id = Some("shiftup-ovh".into());

        let ordered = self.ordered_agents();
        let pick_idx = self.selected_agent.as_deref().and_then(|h| ordered.iter().position(|(a, _)| a.handle == h)).unwrap_or(0);
        if let Some((agent, _)) = ordered.get(pick_idx) {
            self.selected_agent = Some(agent.handle.clone());
            self.agent_list.state_mut().select(pick_idx);
        }
        if !self.pool.accounts.is_empty() {
            self.pool_list.state_mut().select(0);
        }
        if !self.screens.is_empty() {
            self.screen_list.state_mut().select(0);
            if let Some(frame) = decode_png_frame(&self.screens[0].screen_id, &bundle.screen_png) {
                self.screen_frame = Some(frame);
            }
        }
        self.sync_terminal_for_selected(cx);
    }

    fn connect_host(&mut self, host_id: &str, cx: &mut Cx<Self>) {
        let Some(host) = self.config.hosts.iter().find(|h| h.id == host_id).cloned() else { return };
        self.config.active_host_id = Some(host.id.clone());
        let _ = save_config(&self.config);
        self.connecting = true;
        self.connection_error = None;
        let user = self.config.user.clone();
        let active_tree = self.active_tree.clone();
        let hid = host.id.clone();

        cx.work(
            move || -> Result<ConnectedPayload, String> {
                let (conn, hello) = FactoryConn::connect(&host, &user)?;
                let conn = Arc::new(conn);
                let (status, profile) = match hello {
                    ResponseData::Hello { status, profile, .. } => (status, profile),
                    _ => return Err("unexpected Hello response from olo-factoryd".into()),
                };
                let snapshot = fetch_snapshot(&conn, active_tree.or(profile.active_tree.clone()))?;
                Ok(ConnectedPayload { host_id: hid, conn, status, profile, snapshot })
            },
            Msg::Connected,
        );
        cx.invalidate();
    }

    fn refresh_live(&mut self, cx: &mut Cx<Self>) {
        if self.demo_mode {
            self.toast = Some(("Demo fixture refreshed.".into(), false));
            cx.invalidate();
            return;
        }
        let Some(conn) = self.conn.clone() else {
            if let Some(hid) = self.config.active_host_id.clone() {
                self.connect_host(&hid, cx);
            }
            return;
        };
        let tree = self.active_tree.clone();
        cx.work(move || fetch_snapshot(&conn, tree), Msg::Refreshed);
    }

    fn apply_snapshot(&mut self, snap: FullSnapshot, cx: &mut Cx<Self>) {
        self.trees = snap.trees;
        self.active_tree = snap.active_tree;
        self.agents = snap.agents;
        self.board = snap.board;
        self.jobs = snap.jobs;
        self.slots = snap.slots;
        self.pool = snap.pool;
        self.providers = snap.providers;
        self.agy_auth = snap.agy_auth;
        self.vault = snap.vault;
        self.last_updated = current_hhmm();
        if self.selected_vault_item.as_ref().is_none_or(|id| !self.vault.items.iter().any(|i| &i.item_id == id)) {
            self.selected_vault_item = self.vault.items.first().map(|i| i.item_id.clone());
        }
        if self.selected_vault_grant.as_ref().is_none_or(|id| !self.vault.grants.iter().any(|g| &g.grant_id == id)) {
            self.selected_vault_grant = self.vault.grants.first().map(|g| g.grant_id.clone());
        }
        if self.selected_board_entry.as_ref().is_none_or(|id| !self.board.iter().any(|e| &e.id == id)) {
            self.selected_board_entry = self.board.first().map(|e| e.id.clone());
        }
        self.screens = snap.screens;
        self.presence = snap.presence;

        let ordered = self.ordered_agents();
        if let Some(sel) = &self.selected_agent {
            if let Some(idx) = ordered.iter().position(|(a, _)| &a.handle == sel) {
                self.agent_list.state_mut().select(idx);
            } else if let Some((first, _)) = ordered.first() {
                self.selected_agent = Some(first.handle.clone());
                self.agent_list.state_mut().select(0);
            }
        } else if let Some((first, _)) = ordered.first() {
            self.selected_agent = Some(first.handle.clone());
            self.agent_list.state_mut().select(0);
        }
        self.sync_terminal_for_selected(cx);
        cx.invalidate();
    }

    /// Hierarchical agent tree ordering (roots first, children indented under parent;
    /// siblings with attention/problems float to the top of their sibling group).
    fn ordered_agents(&self) -> Vec<(AgentView, usize)> {
        let mut by_parent: HashMap<Option<String>, Vec<AgentView>> = HashMap::new();
        let handles: std::collections::HashSet<&str> = self.agents.iter().map(|a| a.handle.as_str()).collect();
        for a in &self.agents {
            let parent_key = a.parent_handle.as_ref().filter(|p| handles.contains(p.as_str())).cloned();
            by_parent.entry(parent_key).or_default().push(a.clone());
        }
        for list in by_parent.values_mut() {
            list.sort_by(|a, b| agent_priority(&a.state).cmp(&agent_priority(&b.state)).then_with(|| a.handle.cmp(&b.handle)));
        }
        fn walk(parent: Option<String>, depth: usize, map: &HashMap<Option<String>, Vec<AgentView>>, out: &mut Vec<(AgentView, usize)>) {
            if let Some(children) = map.get(&parent) {
                for c in children {
                    out.push((c.clone(), depth));
                    walk(Some(c.handle.clone()), depth + 1, map, out);
                }
            }
        }
        let mut out = Vec::with_capacity(self.agents.len());
        walk(None, 0, &by_parent, &mut out);
        out
    }

    fn current_agent(&self) -> Option<AgentView> {
        let sel = self.selected_agent.as_deref()?;
        self.agents.iter().find(|a| a.handle == sel).cloned()
    }

    fn sync_terminal_for_selected(&mut self, cx: &mut Cx<Self>) {
        let Some(agent) = self.current_agent() else {
            self.terminal.update(cx, |t, cx| {
                t.set_read_only_fork(false, cx);
                t.load_content(b"No agent selected.\r\n", cx);
            });
            return;
        };
        let is_ro_fork = agent.lineage.read_only_fork;
        if self.demo_mode {
            let sample =
                self.demo_terminals.get(&agent.handle).cloned().unwrap_or_else(|| format!("● {} ({})\r\n{}\r\n", agent.handle, agent.cli.as_str(), agent.last_message.clone().unwrap_or_default()));
            self.terminal.update(cx, |t, cx| {
                t.set_read_only_fork(is_ro_fork, cx);
                t.load_content(sample.as_bytes(), cx);
            });
            return;
        }
        self.terminal.update(cx, |t, cx| t.set_read_only_fork(is_ro_fork, cx));
        if let Some(conn) = self.conn.clone() {
            let tree_id = agent.tree_id.clone();
            let handle = agent.handle.clone();
            let messenger = cx.messenger();
            cx.work(
                move || match conn.call(Request::PtyAttach { tree_id: tree_id.clone(), handle: handle.clone(), cols: 100, rows: 30 }) {
                    Ok(ResponseData::PtyAttached { snapshot, .. }) => {
                        messenger.send(Msg::Push(ServerPush::PtySnapshot { tree_id, handle, snapshot }));
                        Ok(String::new())
                    }
                    Ok(_) => Ok(String::new()),
                    Err(e) => Err(e),
                },
                Msg::ActionResult,
            );
        }
    }

    fn current_screen(&self) -> Option<RemoteScreenInfo> {
        let idx = self.screen_list.state().single()?;
        self.screens.get(idx).cloned()
    }

    fn load_selected_screen_frame(&mut self, cx: &mut Cx<Self>) {
        if self.demo_mode {
            return;
        }
        let Some(screen) = self.current_screen() else { return };
        let Some(conn) = self.conn.clone() else { return };
        let sid = screen.screen_id.clone();
        cx.work(
            move || match conn.call(Request::ScreenSnapshot { screen_id: sid.clone() }) {
                Ok(ResponseData::ScreenFrame { png_bytes, .. }) => (sid, png_bytes),
                _ => (sid, Vec::new()),
            },
            |(sid, bytes)| Msg::ScreenFrameLoaded(sid, bytes),
        );
    }

    fn persist_profile(&self) {
        if self.demo_mode {
            return;
        }
        let Some(conn) = self.conn.clone() else { return };
        let Some(mut profile) = self.profile.clone() else { return };
        profile.active_tree = self.active_tree.clone();
        profile.layout_mode = if self.side_pane.collapsed() { "collapsed".into() } else { format!("split:{:.0}", self.side_pane.width()) };
        olo_kit::app_kit::pool::run(move || {
            let _ = conn.call(Request::ProfileSave { profile });
        })
        .detach();
    }

    fn run_daemon_action(&mut self, req: Request, ok_msg: &'static str, cx: &mut Cx<Self>) {
        if self.demo_mode {
            self.toast = Some((format!("{ok_msg} (demo)"), false));
            cx.invalidate();
            return;
        }
        let Some(conn) = self.conn.clone() else {
            self.toast = Some(("Not connected to olo-factoryd.".into(), true));
            cx.invalidate();
            return;
        };
        let tree = self.active_tree.clone();
        let messenger = cx.messenger();
        cx.work(
            move || {
                conn.call(req)?;
                if let Ok(snap) = fetch_snapshot(&conn, tree) {
                    messenger.send(Msg::Refreshed(Ok(snap)));
                }
                Ok(ok_msg.to_owned())
            },
            Msg::ActionResult,
        );
    }

    // ---- Menu Bar ----------------------------------------------------------

    fn menus(&mut self, _cx: &mut Cx<Self>) -> Vec<Menu> {
        let cur = self.current_agent();
        let has_agent = cur.is_some();
        let is_ro_fork = cur.as_ref().is_some_and(|a| a.lineage.read_only_fork);
        let sidebar_label = if self.side_pane.showing() { "Hide Sidebar" } else { "Show Sidebar" };

        let factory_menu = Menu::new("Factory")
            .app_items(None)
            .separator()
            .item("Manage Hosts…", "host.manage")
            .item("Set Up New Host…", "host.setup")
            .item("Deprovision Host…", "host.deprovision")
            .separator()
            .item("Sign In / Change Antigravity Account…", "agy.login")
            .item("Import Password to Lead Vault…", "vault.import")
            .separator()
            .item("Refresh", "refresh")
            .key("r")
            .close_quit();

        let selected_board_item = self.selected_board_entry.as_deref().and_then(|id| self.board.iter().find(|e| e.id == id));
        let board_action_label = match selected_board_item.map(|e| e.section) {
            Some(BoardSection::DecisionsForOwner | BoardSection::BlockedOn) => "Resolve Item",
            _ => "Complete Item",
        };
        let tree_menu = Menu::new("Tree")
            .item("Launch Lead Agent…", "lead.launch")
            .separator()
            .item("Start Tree (Up)", "tree.up")
            .item("Pause Tree", "tree.pause")
            .item("Drain Tree", "tree.drain")
            .item("Restore Tree", "tree.restore")
            .separator()
            .item(board_action_label, "board.complete")
            .enabled(selected_board_item.is_some())
            .item("Adopt Tree from Fork", "tree.adopt")
            .enabled(is_ro_fork);

        let effort_sub = Menu::new("Effort")
            .item("Low", "effort.low")
            .enabled(has_agent)
            .item("Medium", "effort.medium")
            .enabled(has_agent)
            .item("High", "effort.high")
            .enabled(has_agent)
            .item("XHigh", "effort.xhigh")
            .enabled(has_agent)
            .item("Max", "effort.max")
            .enabled(has_agent);

        let is_auto_approve = cur.as_ref().is_some_and(|a| a.auto_approve);
        let is_keep_going = cur.as_ref().is_some_and(|a| a.keep_going);
        let is_full_perms = cur.as_ref().is_some_and(|a| a.full_permissions);

        let agent_menu = Menu::new("Agent")
            .item("Start / Resume", "agent.start")
            .enabled(has_agent)
            .item("Stop", "agent.stop")
            .enabled(has_agent)
            .item("Fork into New Pane", "agent.fork")
            .enabled(has_agent)
            .separator()
            .item("Keep It Going", "agent.keep_going")
            .checked(is_keep_going)
            .enabled(has_agent && !is_ro_fork)
            .item("Auto Approve", "agent.auto_approve")
            .checked(is_auto_approve)
            .enabled(has_agent && !is_ro_fork)
            .item("Full Permissions (Skip Prompts)", "agent.full_permissions")
            .checked(is_full_perms)
            .enabled(has_agent && !is_ro_fork)
            .separator()
            .item("Compact Context", "agent.compact")
            .enabled(has_agent)
            .submenu(effort_sub);

        let mut view_menu = Menu::new("View")
            .item(sidebar_label, "sidebar")
            .key("s")
            .separator()
            .item("Agent", "tab.agent")
            .checked(self.tab == MainTab::Agent)
            .item("Status Board", "tab.board")
            .checked(self.tab == MainTab::Board)
            .item("Vault", "tab.vault")
            .checked(self.tab == MainTab::Vault)
            .item("Providers", "tab.pool")
            .checked(self.tab == MainTab::TokenPool)
            .item("Agent Screens", "tab.screens")
            .checked(self.tab == MainTab::Screens);

        if self.standalone {
            let mode = theme::palette().mode;
            let theme_sub = Menu::new("Appearance").item("Light", "theme.light").checked(mode == ThemeMode::Light).item("Dark", "theme.dark").checked(mode == ThemeMode::Dark);
            view_menu = view_menu.separator().submenu(theme_sub);
        }

        vec![factory_menu, tree_menu, agent_menu, view_menu]
    }

    // ---- Sidebar -----------------------------------------------------------

    fn build_sidebar(&mut self, cx: &mut Cx<Self>, width: f32, tight_v: bool) -> Element {
        let ordered = self.ordered_agents();
        let host_labels: Vec<SharedString> = self.config.hosts.iter().map(|h| SharedString::from(h.label.clone())).collect();
        let host_idx = self.config.active_host_id.as_deref().and_then(|id| self.config.hosts.iter().position(|h| h.id == id)).unwrap_or(0);

        let conn_light = if self.demo_mode || self.conn.is_some() {
            Light::On
        } else if self.connecting {
            Light::Waiting
        } else if self.connection_error.is_some() {
            Light::Down
        } else {
            Light::Off
        };

        let host_bar = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(m::TIGHT))
            .w_full()
            .child(light(conn_light))
            .child(div().flex_1().min_w_0().child(MenuField::new("host-picker", host_labels, host_idx).width((width - 96.0).max(96.0)).on_change(cx.msg_with(|i: &usize| Msg::SelectHost(*i)))))
            .child(Button::new("Hosts…").height(m::CONTROL_HEIGHT).on_click(cx.msg(Msg::OpenManageHosts)));

        let user_summary = if let Some(me) = self.presence.first() { format!("{} ({})", me.handle, me.auth_level.label()) } else { format!("{} (offline)", self.config.user.handle) };

        let mut col = div()
            .flex()
            .flex_col()
            .gap(px(m::STACK))
            .px(px(m::SPACING))
            .py(px(if tight_v { 4.0 } else { m::SPACING }))
            .size_full()
            .child(host_bar)
            .child(StringView::new(user_summary).small(true).dim(true).cut(true).height(m::LABEL_ROW));

        if !self.trees.is_empty() {
            let tree_labels: Vec<SharedString> = self.trees.iter().map(|t| SharedString::from(format!("{} ({}/{})", t.name, t.live_agents, t.total_agents))).collect();
            let tree_idx = self.active_tree.as_deref().and_then(|id| self.trees.iter().position(|t| t.tree_id == id)).unwrap_or(0);
            col = col.child(MenuField::new("tree-picker", tree_labels, tree_idx).width((width - 2.0 * m::SPACING).max(120.0)).on_change(cx.msg_with(|i: &usize| Msg::SelectTree(*i))));
        }

        let agent_cols = vec![Column::new("Agent", (width - 2.0 * m::SPACING - 18.0).max(120.0))];
        let row_count = ordered.len();
        let list = ColumnListView::new(cx, "agent-tree-list", &self.agent_list, agent_cols, row_count, move |this: &Self, cell: &mut Cell, g: &mut Painter| {
            let ordered = this.ordered_agents();
            let Some((agent, depth)) = ordered.get(cell.row) else { return };
            let p = theme::palette();
            let indent = (*depth as f32) * 14.0;
            let b = cell.bounds;
            let x0 = b.left() + px(m::CELL_INSET + indent);

            if *depth > 0 {
                let gx = b.left() + px(m::CELL_INSET + (*depth as f32 - 0.5) * 14.0);
                let guide = style::c(olo_theme::mix(p.document_background, p.document_text, 0.22));
                style::vline(g, gx, b.top(), b.bottom(), guide);
            }

            let y1 = b.top() + px(13.0);
            let st_mark = state_mark(&agent.state);
            paint_status_mark(g, point(x0 + px(4.0), y1), 8.0, st_mark, if cell.selected { p.list_selected_background } else { p.document_background });

            let text_x = x0 + px(14.0);
            let right = b.right() - px(m::CELL_INSET);

            // Right pill column ALWAYS means harness (`claude`, `codex`, `agy`, `pi`).
            let badge_text = cli_short(agent.cli);
            let badge_font = style::mono_font(FontWeight::NORMAL);
            let pill_w = style::pill_width(badge_text, style::SMALL_SIZE - 0.5, &badge_font);
            let (pill_fill, pill_ink) = if cell.selected {
                (cell.text_color.opacity(0.18), cell.text_color)
            } else {
                let bg = olo_theme::mix(p.document_background, p.document_text, 0.09);
                (style::c(bg), style::secondary_text(&p))
            };
            let badge_bounds = style::pill(g, right - px(pill_w), y1, badge_text, style::SMALL_SIZE - 0.5, badge_font, pill_fill, pill_ink);

            let name_color = if cell.selected {
                cell.text_color
            } else if matches!(agent.state, AgentState::AuthExpired { .. } | AgentState::ResumeMismatch { .. }) || matches!(agent.state, AgentState::Exited { code } if code != 0) {
                style::c(olo_theme::readable(p.failure, p.document_background, 4.5))
            } else {
                cell.text_color
            };
            let name_max = (badge_bounds.left() - text_x - px(6.0)).max(px(20.0));
            style::label_fit(g, text_x, y1, style::Align::Left, agent.handle.clone(), style::PLAIN_SIZE, style::ui_font(FontWeight::BOLD), name_color, name_max);

            let y2 = b.top() + px(28.0);
            let sub = agent_subline(agent);
            let is_warn = matches!(
                agent.state,
                AgentState::WaitingApproval(_) | AgentState::WaitingQuestion(_) | AgentState::QueuedQuestion(_) | AgentState::ProviderCapacity { .. } | AgentState::QuotaExhausted { .. }
            );
            let sub_color = if is_warn {
                if cell.selected { warning_ink_on(p.list_selected_background, &p) } else { warning_ink_on(p.document_background, &p) }
            } else if cell.selected {
                cell.text_color.opacity(0.85)
            } else {
                style::secondary_text(&p)
            };
            let sub_max = (right - text_x).max(px(20.0));
            style::label_fit_words(g, text_x, y2, style::Align::Left, sub.clone(), style::SMALL_SIZE, style::ui_font(FontWeight::NORMAL), sub_color, sub_max);

            cell.say(format!("{} {} {}", agent.handle, badge_text, sub));
        })
        .no_header()
        .row_height(40.0)
        .empty_text(if self.connecting {
            "Connecting to host…"
        } else if self.is_disconnected() {
            "Not connected"
        } else {
            "No agents in this tree."
        })
        .on_select(cx.msg(Msg::SelectAgentRow))
        .on_open(cx.msg_with(|_: &usize| Msg::SelectAgentRow));

        if self.is_disconnected() {
            let empty_sidebar = factory_empty_well("agent-factory", "Not Connected", "Set up this host or open Hosts… above to connect.", width < 220.0);
            return col.child(empty_sidebar).into_element();
        }
        col.child(div().flex_1().min_h_0().w_full().child(list)).into_element()
    }

    // ---- Tab 0: Agent Workspace -------------------------------------------

    fn build_agent_tab(&mut self, cx: &mut Cx<Self>, avail_w: f32, avail_h: f32) -> Element {
        let p = theme::palette();
        let Some(agent) = self.current_agent() else {
            let empty_well =
                factory_empty_well("agent-factory", "No Agent Selected", "Choose an agent from the tree on the left, or launch a lead agent to get started.", avail_w < 460.0 || avail_h < 280.0);
            let footer =
                div().flex().flex_row().items_center().justify_end().w_full().flex_shrink_0().child(Button::new("Launch Lead Agent…").default(true).on_click(cx.msg(Msg::OpenLaunchLeadDialog)));
            return div().flex().flex_col().gap(px(m::STACK)).size_full().child(empty_well).child(footer).into_element();
        };

        let session_short = agent.lineage.conversation_id.as_deref().map(|s| if s.len() > 8 { &s[..8] } else { s }).unwrap_or("new");
        let effort_str = agent.effort.map(|e| e.as_str()).unwrap_or("default");
        let meta = format!(
            "{} · {} effort · session {} · {:.0}% ctx · {:.0}% CPU{}",
            agent.model.as_deref().unwrap_or("default"),
            effort_str,
            session_short,
            agent.usage.context_pct,
            agent.resources.cpu_pct,
            agent.owner_label.as_deref().map(|o| format!(" · {o}")).unwrap_or_default(),
        );

        let is_running = agent.has_pty && !matches!(agent.state, AgentState::Stopped | AgentState::Done | AgentState::Exited { .. });
        let has_alert = agent.lineage.read_only_fork || matches!(agent.state, AgentState::WaitingApproval(_));
        // Fold header by HEIGHT as well as WIDTH so horizontal-third and short horizontal-half tiles
        // always keep ample readable terminal rows (even when an approval or fork alert is open).
        let compact_h = avail_h < 280.0 || (has_alert && avail_h < 350.0);

        // Line 1: status mark, handle, unified harness pill, and single Start/Stop toggle aligned top-right.
        let mut title_left = div().flex().flex_row().items_center().gap(px(m::TIGHT)).flex_1().min_w_0();
        if self.side_pane.alone() {
            title_left = title_left.child(ArrowButton::back("Show Agent Tree").on_click(cx.msg(Msg::ShowSidebar)));
        }
        title_left = title_left.child(status_mark_el(state_mark(&agent.state), p.panel_background)).child(StringView::new(agent.handle.clone()).bold(true).height(m::LABEL_ROW)).child(factory_pill(
            cli_short(agent.cli),
            true,
            false,
        ));
        if (avail_w < 540.0 || compact_h) && agent.full_permissions && !agent.lineage.read_only_fork {
            title_left = title_left.child(factory_pill("Full Permissions", false, false));
        }
        if compact_h && avail_w >= 540.0 {
            title_left = title_left.child(div().flex_1().min_w_0().pl(px(4.0)).child(StringView::new(meta.clone()).small(true).dim(true).cut_words(true).height(m::LABEL_ROW)));
        }

        let toggle_btn = if is_running { Button::new("Stop").small().on_click(cx.msg(Msg::StopAgent)) } else { Button::new("Start").small().on_click(cx.msg(Msg::StartAgent)) };

        let line1 = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(m::SPACING))
            .w_full()
            .h(px(if compact_h { 20.0 } else { 22.0 }))
            .child(title_left)
            .child(div().flex_shrink_0().child(toggle_btn));

        // Fold permission checkboxes away when narrow OR height-constrained; checkboxes stay reachable
        // in the Agent menu (no redundant "Use Agent menu…" hint row taking vertical space).
        let line3: Option<Element> = if agent.lineage.read_only_fork || compact_h || avail_w < 540.0 {
            None
        } else {
            Some(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(m::SPACING))
                    .h(px(m::CONTROL_HEIGHT))
                    .child(
                        CheckBox::new("Auto Approve", !agent.full_permissions && agent.auto_approve)
                            .height(m::CONTROL_HEIGHT)
                            .enabled(!agent.full_permissions)
                            .tip(if agent.full_permissions { "Disabled while Full Permissions is enabled." } else { "Automatically approve safe-once prompts after a brief grace window." })
                            .on_toggle(cx.msg_with(|v: &bool| Msg::ToggleAgentAutoApprove(*v))),
                    )
                    .child(
                        CheckBox::new("Keep It Going", agent.keep_going)
                            .height(m::CONTROL_HEIGHT)
                            .tip("Nudge the agent to continue working whenever its turn ends while unfinished.")
                            .on_toggle(cx.msg_with(|v: &bool| Msg::ToggleAgentKeepGoing(*v))),
                    )
                    .child(
                        CheckBox::new("Full Permissions", agent.full_permissions)
                            .height(m::CONTROL_HEIGHT)
                            .tip("Skip all harness approval prompts. Restarts gracefully when idle and resumes.")
                            .on_toggle(cx.msg_with(|v: &bool| Msg::ToggleAgentFullPermissions(*v))),
                    )
                    .into_element(),
            )
        };

        let header_inner = if compact_h {
            div().flex().flex_col().w_full().child(line1)
        } else {
            div().flex().flex_col().gap(px(3.0)).w_full().child(line1).child(StringView::new(meta).small(true).dim(true).cut_words(true).height(m::LABEL_ROW)).children(line3)
        };
        let header_card = if compact_h { olo_card_compact("agent-head-card", None, None, header_inner) } else { olo_card("agent-head-card", None, None, header_inner) };

        let stack_gap = if compact_h && has_alert && avail_h < 180.0 {
            3.0
        } else if compact_h {
            m::TIGHT
        } else {
            m::STACK
        };
        let mut col = div().flex().flex_col().gap(px(stack_gap)).size_full().child(header_card);

        // Read-only fork stated ONCE as a calm BeOS caution alert (compact 1-row banner on short height!).
        if agent.lineage.read_only_fork {
            let parent_id = agent.lineage.fork_of_session_id.as_deref().unwrap_or("original");
            let parent_owner = agent.parent_handle.as_deref().unwrap_or("lead");
            let fork_alert = if avail_h < 280.0 {
                // 8pt outer vertical padding = 1pt border + 4pt clearance + 3pt default button ring.
                olo_card_alert_compact(
                    "fork-alert-card",
                    None,
                    Some(AMBER_WARN),
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(m::SPACING))
                        .w_full()
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(m::TIGHT))
                                .flex_1()
                                .min_w_0()
                                .child(status_mark_el(StatusMark::Warning, p.panel_background))
                                .child(StringView::new(format!("Read-only fork of {parent_id} · writes stay routed to {parent_owner}")).small(true).cut_words(true).height(m::LABEL_ROW)),
                        )
                        .child(Button::new("Adopt Tree").small().default(true).on_click(cx.msg(Msg::AdoptFork))),
                )
            } else {
                beos_alert_card(
                    "fork-alert-card",
                    "warning",
                    AMBER_WARN,
                    format!("Read-Only Fork of Session {parent_id}"),
                    vec![
                        StringView::new(format!("Tree writes and peer replies stay routed to {parent_owner}. Adopting promotes this fork to own the tree and switches {parent_owner} to read-only."))
                            .small(true)
                            .dim(true)
                            .wrap(true)
                            .into_element(),
                    ],
                    button_row().child(Button::new("Adopt Tree").default(true).on_click(cx.msg(Msg::AdoptFork))),
                )
            };
            col = col.child(fork_alert);
        }

        // Standing approval box as a clean BeOS alert: full 32pt BeOS card at normal height,
        // compact 2-line BeOS alert strip on horizontal-third height so the terminal keeps readable rows!
        if let AgentState::WaitingApproval(ref box_info) = agent.state {
            let cmd_line = box_info.command.clone().unwrap_or_else(|| box_info.summary.clone());
            let tool_name = box_info.tool.as_deref().unwrap_or("command");
            let title = format!("{} wants to run {tool_name}", agent.handle);

            // Order buttons BeOS-style (reject left, persistent middle, safe Allow Once default right).
            let mut ordered_choices: Vec<&olo_factory_proto::ApprovalChoice> = Vec::with_capacity(box_info.choices.len());
            for ch in box_info.choices.iter().filter(|c| c.is_reject) {
                ordered_choices.push(ch);
            }
            for ch in box_info.choices.iter().filter(|c| !c.is_reject && !c.safe_once) {
                ordered_choices.push(ch);
            }
            for ch in box_info.choices.iter().filter(|c| c.safe_once) {
                ordered_choices.push(ch);
            }
            if ordered_choices.is_empty() {
                ordered_choices.extend(box_info.choices.iter());
            }

            let compact_approval = avail_h < 280.0;
            let mut actions = button_row();
            for ch in ordered_choices {
                let clean_lbl = clean_approval_button_label(ch, avail_w);
                let aid = box_info.approval_id.clone();
                let idx = ch.index;
                let changes = ch.changes_mode;
                let mut btn = Button::new(clean_lbl).id(format!("approve-{idx}")).tip(format!("Shortcut: choice {} ({})", ch.index, ch.label)).on_click(cx.msg(Msg::ApproveChoice(aid, idx, changes)));
                if compact_approval {
                    btn = btn.small();
                }
                if ch.safe_once {
                    btn = btn.default(true);
                }
                actions = actions.child(btn);
            }

            let approval_card = if compact_approval {
                let top_line = div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(m::TIGHT))
                    .flex_1()
                    .min_w_0()
                    .child(status_mark_el(StatusMark::Warning, p.panel_background))
                    .child(StringView::new(title).bold(true).height(m::LABEL_ROW))
                    .child(div().flex_1().min_w_0().child(StringView::new(format!("$ {cmd_line}")).mono(true).small(true).dim(true).cut(true).height(m::LABEL_ROW)));
                if avail_w >= 760.0 {
                    // 8pt outer vertical padding = 1pt border + 4pt clearance + 3pt default button ring.
                    olo_card_alert_compact(
                        "approval-box-card",
                        None,
                        Some(AMBER_WARN),
                        div().flex().flex_row().items_center().justify_between().gap(px(m::SPACING)).w_full().child(top_line).child(div().flex_shrink_0().child(actions)),
                    )
                } else {
                    olo_card_alert_compact("approval-box-card", None, Some(AMBER_WARN), div().flex().flex_col().gap(px(4.0)).w_full().child(top_line).child(actions))
                }
            } else {
                let cmd_well = div()
                    .relative()
                    .w_full()
                    .px(px(8.0))
                    .py(px(4.0))
                    .child(
                        canvas(move |g, b| {
                            let p = theme::palette();
                            let bg = style::card_ink(&p).well;
                            g.paint_quad(fill(style::snap(g, b), bg).corner_radii(px(3.0)));
                        })
                        .paint_key(style::key(("cmd-well", p.mode as u8)))
                        .absolute()
                        .inset_0(),
                    )
                    .child(StringView::new(format!("$ {cmd_line}")).mono(true).cut(true).height(m::LABEL_ROW));

                let mut alert_body: Vec<Element> = Vec::new();
                if !box_info.summary.trim().is_empty() && box_info.command.is_some() {
                    alert_body.push(StringView::new(box_info.summary.clone()).small(true).dim(true).wrap(true).into_element());
                }
                alert_body.push(cmd_well.into_element());
                beos_alert_card("approval-box-card", "warning", AMBER_WARN, title, alert_body, actions)
            };
            col = col.child(approval_card);
        } else if let AgentState::ProviderCapacity { ref provider, retry_after_secs, ref detail } = agent.state {
            let accent = warning_ink_on(p.panel_background, &p);
            let msg = format!("Transient {provider} capacity ({}) — {detail}", retry_after_secs.map(|s| format!("retrying in {s}s")).unwrap_or_else(|| "retrying".into()));
            col = col.child(olo_card("cap-notice-card", Some(AMBER_WARN), None, StringView::new(msg).small(true).color(accent).cut_words(true).height(m::LABEL_ROW)));
        }

        let term_min_h = if has_alert && compact_h { 36.0 } else { 44.0 };
        col = col.child(div().flex_1().min_h(px(term_min_h)).w_full().child(self.terminal.element()));

        let has_prompt = !self.prompt_field.read(cx).text().trim().is_empty();
        let mut composer = div().flex().flex_row().items_center().gap(px(m::TIGHT)).w_full().flex_shrink_0();
        if avail_w >= 540.0 {
            let env_opts = vec![SharedString::from("Human"), SharedString::from("Peer"), SharedString::from("Relayed")];
            composer = composer.child(MenuField::new("envelope-picker", env_opts, self.envelope_idx).on_change(cx.msg_with(|i: &usize| Msg::SelectEnvelope(*i))));
        }
        composer = composer.child(div().flex_1().min_w_0().child(TextControl::new(cx, &self.prompt_field)));
        if avail_w >= 460.0 {
            composer = composer.child(
                CheckBox::new("Pin", self.pin_message)
                    .height(m::CONTROL_HEIGHT)
                    .tip("Keep in durable inbox and re-inject after context compaction.")
                    .on_toggle(cx.msg_with(|b: &bool| Msg::TogglePin(*b))),
            );
        }
        composer = composer.child(Button::new("Send").enabled(has_prompt).on_click(cx.msg(Msg::SendPrompt)));

        col.child(composer).into_element()
    }

    // ---- Tab 1: Status Board & Jobs/Slots ----------------------------------

    fn build_board_tab(&mut self, cx: &mut Cx<Self>, avail_w: f32, avail_h: f32) -> Element {
        let p = theme::palette();
        let gutter_bg = style::card_paper(&p).0;
        let blocked_count = self.board.iter().filter(|e| e.section == BoardSection::BlockedOn).count();
        let board_summary = if blocked_count > 0 { format!("{} items · {blocked_count} blocked", self.board.len()) } else { format!("{} items", self.board.len()) };

        // Fixed canonical section order: Decisions for Owner FIRST (waits on the person!),
        // then Blocked On, Doing, Next. Neutral headings, no permanent "Done" links on healthy rows.
        const SECTION_ORDER: [BoardSection; 4] = [BoardSection::DecisionsForOwner, BoardSection::BlockedOn, BoardSection::Doing, BoardSection::Next];

        let mut sections_col = div().flex().flex_col().gap(px(m::SECTION + 4.0)).p(px(m::SPACING)).w_full();
        for section in SECTION_ORDER {
            let entries: Vec<BoardEntry> = self.board.iter().filter(|e| e.section == section).cloned().collect();
            let card_accent = match section {
                BoardSection::BlockedOn => Some(AMBER_WARN),
                _ => None,
            };

            let heading_row = div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .w_full()
                .child(StringView::new(section.label()).bold(true).height(m::LABEL_ROW))
                .child(StringView::new(entries.len().to_string()).small(true).dim(true).height(m::LABEL_ROW));

            let mut sec_box = div().flex().flex_col().gap(px(m::TIGHT)).w_full().child(heading_row);
            if entries.is_empty() {
                sec_box = sec_box.child(olo_card(format!("board-empty-{}", section.as_str()), None, None, StringView::new("No items in this section.").small(true).dim(true).height(m::LABEL_ROW)));
            } else {
                for entry in entries {
                    let owner = entry.owner.clone().unwrap_or_else(|| entry.updated_by.clone());
                    let entry_id = entry.id.clone();
                    let selected = self.selected_board_entry.as_deref() == Some(entry.id.as_str());
                    let title_ink = if selected { Some(style::c(p.list_selected_item_text)) } else { None };
                    let sub_ink = if selected { Some(style::c(p.list_selected_item_text).opacity(0.85)) } else { None };

                    // Keep embedded CLI commands (e.g. `jato test -p ...`) on their own unbroken monospace line!
                    let (lead_text, cmd_opt) = split_embedded_command(&entry.text);
                    let mut text_sv = StringView::new(lead_text).wrap(true);
                    if let Some(c) = title_ink {
                        text_sv = text_sv.color(c);
                    }
                    let mut card_body = div().flex().flex_col().gap(px(4.0)).w_full().child(text_sv);
                    if let Some(cmd) = cmd_opt {
                        let mut cmd_sv = StringView::new(cmd).mono(true).small(true).cut(true).height(m::LABEL_ROW);
                        cmd_sv = if let Some(c) = sub_ink { cmd_sv.color(c) } else { cmd_sv.dim(true) };
                        card_body = card_body.child(cmd_sv);
                    }
                    card_body = card_body.child(div().flex().flex_row().items_center().justify_between().w_full().child(factory_pill(owner, true, selected)));

                    let card = olo_card_selectable(format!("board-card-{}", entry.id), selected, card_accent, card_body);
                    let clickable = div()
                        .w_full()
                        .cursor_pointer()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, e: &olo_kit::MouseDownEvent, cx| {
                                if e.click_count >= 2 {
                                    this.message(Msg::RemoveBoardEntry(entry_id.clone()), cx);
                                } else {
                                    this.message(Msg::SelectBoardEntry(entry_id.clone()), cx);
                                }
                            }),
                        )
                        .child(card);
                    sec_box = sec_box.child(clickable);
                }
            }
            sections_col = sections_col.child(sec_box);
        }

        let sec_opts: Vec<SharedString> = vec![SharedString::from("Decisions"), SharedString::from("Blocked"), SharedString::from("Doing"), SharedString::from("Next")];
        let selected_board = self.selected_board_entry.as_deref().and_then(|id| self.board.iter().find(|e| e.id == id));
        let complete_label = match selected_board.map(|e| e.section) {
            Some(BoardSection::DecisionsForOwner | BoardSection::BlockedOn) => "Resolve Item",
            _ => "Complete Item",
        };
        let has_board_input = !self.board_field.read(cx).text().trim().is_empty();

        let mut board_head_left = div().flex().flex_row().items_center().gap(px(m::TIGHT)).flex_shrink_0();
        if self.side_pane.alone() {
            board_head_left = board_head_left.child(ArrowButton::back("Show Agent Tree").on_click(cx.msg(Msg::ShowSidebar)));
        }
        board_head_left = board_head_left.child(StringView::new("Tree Status Board").bold(true).height(m::LABEL_ROW));

        let board_pane = div()
            .flex()
            .flex_col()
            .gap(px(m::STACK))
            .flex_1()
            .min_w_0()
            .min_h_0()
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(m::SPACING))
                    .w_full()
                    .child(board_head_left)
                    .child(StringView::new(board_summary).small(true).dim(true).height(m::LABEL_ROW)),
            )
            .child(div().flex_1().min_h_0().w_full().child(ScrollView::new(&self.board_scroll).border(true).background(gutter_bg).child(sections_col)))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(m::TIGHT))
                    .w_full()
                    .flex_shrink_0()
                    .child(MenuField::new("board-sec", sec_opts, self.board_section_idx).on_change(cx.msg_with(|i: &usize| Msg::SelectBoardSection(*i))))
                    .child(div().flex_1().min_w_0().child(TextControl::new(cx, &self.board_field)))
                    .child(Button::new("Add").height(m::CONTROL_HEIGHT).enabled(has_board_input).on_click(cx.msg(Msg::AddBoardEntry))),
            );

        // Right column: Counted Resource Slot Cards + Daemon Jobs Table.
        // Side-by-side down to 540pt (so 640×400 quarter tiles keep full vertical room for both Board cards & Jobs!);
        // stacked vertically only in portrait narrow layouts (<540pt like vertical thirds).
        let stacked = avail_w < 540.0;
        let pane_inner_w = (avail_w - 24.0).max(200.0);
        let jobs_w = if !stacked { (pane_inner_w - GUTTER) * 0.50 } else { pane_inner_w };
        let jobs_inner = (jobs_w - 28.0).max(160.0);
        let job_cols = if jobs_inner >= 415.0 {
            vec![
                Column::new("Job", (jobs_inner - 246.0).max(150.0)),
                Column::new("Slot", 54.0).fits_title(),
                Column::new("Holder", 62.0).fits_title(),
                Column::new("Elapsed", 54.0).right().fits_title(),
                Column::new("Status", 72.0).fits_title(),
            ]
        } else if jobs_inner >= 332.0 {
            vec![
                Column::new("Job", (jobs_inner - 182.0).max(146.0)),
                Column::new("Slot", 52.0).fits_title(),
                Column::new("Elapsed", 54.0).right().fits_title(),
                Column::new("Status", 72.0).fits_title(),
            ]
        } else if jobs_inner >= 240.0 {
            vec![Column::new("Job", (jobs_inner - 130.0).max(106.0)), Column::new("Slot", 52.0).fits_title(), Column::new("Status", 72.0).fits_title()]
        } else {
            vec![Column::new("Job", (jobs_inner - 76.0).max(96.0)), Column::new("Status", 72.0).fits_title()]
        };
        let col_mode = job_cols.len();
        let now_jobs = olo_factory_proto::now_ms();
        let jobs_table = ColumnListView::new(cx, "jobs-list", &self.job_list, job_cols, self.jobs.len(), move |this: &Self, cell: &mut Cell, g: &mut Painter| {
            let Some(job) = this.jobs.get(cell.row) else { return };
            let p = theme::palette();
            let paint_status = |cell: &mut Cell, g: &mut Painter, job: &JobRecord| {
                let (mark, txt) = match job.status {
                    JobStatus::Running => (StatusMark::Busy, "Running"),
                    JobStatus::Queued => (StatusMark::Warning, "Queued"),
                    JobStatus::Succeeded => (StatusMark::Healthy, "Passed"),
                    JobStatus::Failed => (StatusMark::Error, "Failed"),
                    JobStatus::Cancelled => (StatusMark::Off, "Cancelled"),
                };
                let dot_x = cell.bounds.left() + px(m::CELL_INSET + 4.0);
                paint_status_mark(g, point(dot_x, cell.bounds.center().y), 7.5, mark, if cell.selected { p.list_selected_background } else { p.document_background });
                let rest = Bounds::from_corners(point(dot_x + px(8.0), cell.bounds.top()), cell.bounds.bottom_right());
                style::label_fit(
                    g,
                    rest.left(),
                    rest.center().y,
                    style::Align::Left,
                    txt,
                    style::PLAIN_SIZE,
                    style::ui_font(FontWeight::NORMAL),
                    cell.text_color,
                    (rest.size.width - px(4.0)).max(px(0.0)),
                );
                cell.say(txt);
            };
            match (col_mode, cell.column) {
                (_, 0) => cell.text(g, job.name.clone()),
                (5, 1) | (4, 1) | (3, 1) => {
                    let s = job.slot_name.as_deref().or(job.lock_name.as_deref()).unwrap_or("—");
                    cell.text_with(g, s.to_owned(), style::mono_font(FontWeight::NORMAL), if cell.selected { cell.text_color } else { style::secondary_text(&p) });
                }
                (5, 2) => {
                    let h = job.requested_by.as_deref().unwrap_or("—");
                    cell.text_with(g, h.to_owned(), style::mono_font(FontWeight::NORMAL), if cell.selected { cell.text_color } else { style::secondary_text(&p) });
                }
                (5, 3) | (4, 2) => {
                    let elapsed = format_elapsed_ms(job.started_at, job.finished_at, now_jobs);
                    cell.text_with(g, elapsed, style::ui_font(FontWeight::NORMAL), if cell.selected { cell.text_color } else { style::secondary_text(&p) });
                }
                _ => paint_status(cell, g, job),
            }
        })
        .empty_text("No daemon jobs yet.");

        let slots_stacked = jobs_w < 320.0;
        let mut slots_row = if slots_stacked { div().flex().flex_col().gap(px(m::TIGHT)).w_full().flex_shrink_0() } else { div().flex().flex_row().gap(px(m::STACK)).w_full().flex_shrink_0() };
        for slot in &self.slots {
            let held = slot.held_by.len();
            let cap = slot.capacity.max(1) as usize;
            let frac = (held as f32 / cap as f32).clamp(0.0, 1.0);
            let full = held >= cap;
            let bar_elem = canvas(move |g, b| {
                let p = theme::palette();
                let fill_c = if full { Some(style::c(AMBER_WARN)) } else { Some(style::neutral_bar(&p)) };
                level_bar(g, b, frac, fill_c, &p);
            })
            .paint_key(style::key((&slot.name, held, cap)))
            .w_full()
            .h(px(10.0));

            let holders_line = if slot.held_by.is_empty() { "Idle · no holders".to_owned() } else { slot.held_by.join(", ") };
            let queue_line = if slot.queued.is_empty() { "No waiters queued".to_owned() } else { format!("{} queued ({})", slot.queued.len(), slot.queued.join(", ")) };
            let count_sv = if full {
                StringView::new(format!("{held} / {cap}")).bold(true).color(warning_ink_on(p.panel_background, &p)).height(m::LABEL_ROW)
            } else {
                StringView::new(format!("{held} / {cap}")).bold(true).height(m::LABEL_ROW)
            };
            let slot_card = olo_card(
                format!("slot-card-{}", slot.name),
                full.then_some(AMBER_WARN),
                None,
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .w_full()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(m::TIGHT))
                            .w_full()
                            .child(div().flex_1().min_w_0().child(StringView::new(format!("Slot: {}", slot.name)).bold(true).cut(true).height(m::LABEL_ROW)))
                            .child(div().flex_shrink_0().child(count_sv)),
                    )
                    .child(bar_elem)
                    .child(StringView::new(holders_line).small(true).dim(true).cut(true).height(m::LABEL_ROW))
                    .child(StringView::new(queue_line).small(true).dim(true).cut(true).height(m::LABEL_ROW)),
            );
            slots_row = if slots_stacked { slots_row.child(slot_card) } else { slots_row.child(div().flex_1().min_w_0().child(slot_card)) };
        }

        let show_slots = !self.slots.is_empty() && ((!stacked && avail_h >= 300.0) || (stacked && avail_h >= 460.0));
        let compact_slot_warn: Option<Element> = (!show_slots)
            .then(|| {
                let busy: Vec<String> = self
                    .slots
                    .iter()
                    .filter(|s| s.held_by.len() >= s.capacity.max(1) as usize || !s.queued.is_empty())
                    .map(|s| {
                        let q = if s.queued.is_empty() { String::new() } else { format!(" · {} queued ({})", s.queued.len(), s.queued.join(", ")) };
                        format!("Slot {}: {}/{}{}", s.name, s.held_by.len(), s.capacity.max(1), q)
                    })
                    .collect();
                if busy.is_empty() {
                    None
                } else {
                    Some(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(m::TIGHT))
                            .w_full()
                            .flex_shrink_0()
                            .child(status_mark_el(StatusMark::Warning, p.panel_background))
                            .child(StringView::new(busy.join("   ")).small(true).color(warning_ink_on(p.panel_background, &p)).cut_words(true).height(m::LABEL_ROW))
                            .into_element(),
                    )
                }
            })
            .flatten();

        let jobs_header = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .w_full()
            .child(StringView::new("Daemon Jobs & Resource Slots").bold(true).height(m::LABEL_ROW))
            .child(StringView::new(format!("{} jobs", self.jobs.len())).small(true).dim(true).height(m::LABEL_ROW));

        let body: Element = if !stacked {
            let jobs_pane = div()
                .flex()
                .flex_col()
                .gap(px(m::STACK))
                .flex_1()
                .min_w_0()
                .min_h_0()
                .child(jobs_header)
                .children(show_slots.then_some(slots_row))
                .children(compact_slot_warn)
                .child(div().flex_1().min_h_0().w_full().child(jobs_table));
            div().flex().flex_row().gap(px(GUTTER)).flex_1().min_h_0().w_full().child(board_pane).child(jobs_pane).into_element()
        } else {
            // In stacked narrow/quarter tiles: Board keeps flexible height, Jobs table sizes tightly to its rows,
            // and any full/queued slot stays visible as a compact amber banner!
            let rows_visible = self.jobs.len().clamp(1, 3) as f32;
            let table_h = rows_visible * 24.0 + 30.0;
            let jobs_pane = div()
                .flex()
                .flex_col()
                .gap(px(m::TIGHT))
                .w_full()
                .flex_shrink_0()
                .child(jobs_header)
                .children(show_slots.then_some(slots_row))
                .children(compact_slot_warn)
                .child(div().h(px(table_h)).w_full().flex_shrink_0().child(jobs_table));
            div().flex().flex_col().gap(px(m::STACK)).flex_1().min_h_0().w_full().child(board_pane).child(jobs_pane).into_element()
        };

        let show_footer = avail_h >= 290.0;
        let footer: Option<Element> = show_footer.then(|| {
            let updated_lbl = (!self.last_updated.is_empty()).then(|| format!("Updated {}", self.last_updated));
            if avail_w >= 540.0 {
                let mut right = div().flex().flex_row().items_center().gap(px(m::SPACING));
                if let Some(u) = updated_lbl {
                    right = right.child(StringView::new(u).small(true).dim(true).height(m::LABEL_ROW));
                }
                right = right.child(Button::new("Refresh").on_click(cx.listener(|this, _, cx| this.refresh_live(cx))));
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(m::TIGHT))
                    .w_full()
                    .flex_shrink_0()
                    .child(Button::new(complete_label).enabled(selected_board.is_some()).on_click(cx.msg(Msg::CompleteSelectedBoardEntry)))
                    .child(right)
                    .into_element()
            } else {
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(m::TIGHT))
                    .w_full()
                    .flex_shrink_0()
                    .child(
                        Button::new(if matches!(selected_board.map(|e| e.section), Some(BoardSection::DecisionsForOwner | BoardSection::BlockedOn)) { "Resolve" } else { "Complete" })
                            .small()
                            .enabled(selected_board.is_some())
                            .on_click(cx.msg(Msg::CompleteSelectedBoardEntry)),
                    )
                    .child(Button::new("Refresh").small().on_click(cx.listener(|this, _, cx| this.refresh_live(cx))))
                    .into_element()
            }
        });

        div().flex().flex_col().gap(px(m::STACK)).size_full().child(body).children(footer).into_element()
    }

    // ---- Tab 2: Scoped Lead & Subagent Passwords Vault ---------------------

    fn subagent_handles(&self) -> Vec<String> {
        let owner = if self.vault.owner_handle.is_empty() { "lead" } else { self.vault.owner_handle.as_str() };
        let mut out: Vec<String> = self.agents.iter().filter(|a| a.handle != owner && !a.lineage.read_only_fork).map(|a| a.handle.clone()).collect();
        out.sort();
        out
    }

    fn vault_items_for_screen(&self, scr: &RemoteScreenInfo) -> Vec<VaultItemSummary> {
        let Some(agent) = scr.assigned_agent.as_deref() else { return Vec::new() };
        let owner = if self.vault.owner_handle.is_empty() { "lead" } else { self.vault.owner_handle.as_str() };
        if agent == owner {
            return self.vault.items.clone();
        }
        let now = olo_factory_proto::now_ms();
        let active: Vec<&VaultGrantInfo> = self.vault.grants.iter().filter(|g| g.grantee_handle == agent && g.expires_at.is_none_or(|e| e > now)).collect();
        let mut out = Vec::new();
        for item in &self.vault.items {
            let matching: Vec<&&VaultGrantInfo> = active.iter().filter(|g| g.item_id == item.item_id).collect();
            if matching.is_empty() {
                continue;
            }
            let mut copy = item.clone();
            let all = matching.iter().any(|g| g.allowed_fields.is_empty());
            if !all {
                copy.field_keys.retain(|k| matching.iter().any(|g| g.allowed_fields.iter().any(|a| a.eq_ignore_ascii_case(k))));
            }
            out.push(copy);
        }
        out
    }

    fn build_vault_tab(&mut self, cx: &mut Cx<Self>, avail_w: f32, _avail_h: f32) -> Element {
        let p = theme::palette();
        let now = olo_factory_proto::now_ms();
        let owner = if self.vault.owner_handle.is_empty() { "lead".to_owned() } else { self.vault.owner_handle.clone() };
        let has_selection = self.selected_vault_item.as_ref().is_some_and(|id| self.vault.items.iter().any(|i| &i.item_id == id));
        let has_grant_selection = self.selected_vault_grant.as_ref().is_some_and(|id| self.vault.grants.iter().any(|g| &g.grant_id == id));
        let has_subagents = !self.subagent_handles().is_empty();

        let synced_screen_count = self.screens.iter().filter(|s| !self.vault_items_for_screen(s).is_empty()).count();

        let items_count_lbl = if self.vault.items.len() == 1 { "1 item".to_owned() } else { format!("{} items", self.vault.items.len()) };
        let shares_count_lbl = match (self.vault.grants.len(), synced_screen_count) {
            (g, 0) => format!("{g} active"),
            (g, 1) => format!("{g} active · 1 screen"),
            (g, s) => format!("{g} active · {s} screens"),
        };

        // Left well: Lead Vault items (quiet cards, zero green/blue left bars, unified selection look,
        // monospace op:// ref as secondary text so field lists never clip!).
        let items_well: Element = if self.vault.items.is_empty() {
            factory_empty_well(
                "passwords",
                "Lead Vault Is Empty",
                "Import logins or API tokens from your local Olo Passwords or 1Password to share with the lead agent and its subagents.",
                avail_w < 460.0,
            )
        } else {
            let mut list_col = div().flex().flex_col().gap(px(m::STACK)).w_full().p(px(m::SPACING));
            for item in &self.vault.items {
                let selected = self.selected_vault_item.as_deref() == Some(item.item_id.as_str());
                let item_id = item.item_id.clone();
                let sub_line = match (&item.username, &item.url) {
                    (Some(u), Some(url)) => format!("{u} · {url}"),
                    (Some(u), None) => u.clone(),
                    (None, Some(url)) => url.clone(),
                    (None, None) => item.category.clone(),
                };
                let title_ink = if selected { Some(style::c(p.list_selected_item_text)) } else { None };
                let sub_ink = if selected { Some(style::c(p.list_selected_item_text).opacity(0.85)) } else { None };
                let mut title_sv = StringView::new(item.title.clone()).bold(true).cut(true).height(m::LABEL_ROW);
                if let Some(c) = title_ink {
                    title_sv = title_sv.color(c);
                }
                let mut top_row = div().flex().flex_row().items_center().justify_between().gap(px(m::TIGHT)).w_full().child(div().flex_1().min_w_0().child(title_sv));
                if item.active_grants > 0 {
                    let lbl = if item.active_grants == 1 { "1 share".to_owned() } else { format!("{} shares", item.active_grants) };
                    top_row = top_row.child(factory_pill(lbl, false, selected));
                }

                // Render op:// path concisely as monospace secondary text (NOT a bold pill!) so fields never clip.
                let src_short = item.source_op_ref.as_deref().map(short_op_vault_ref).unwrap_or_else(|| "Manual".to_owned());
                let fields_txt = if item.field_keys.is_empty() { "no fields".to_owned() } else { item.field_keys.join(", ") };
                let mut src_sv = StringView::new(src_short).mono(true).small(true).height(m::LABEL_ROW);
                src_sv = if let Some(c) = sub_ink { src_sv.color(c) } else { src_sv.dim(true) };
                let mut fields_sv = StringView::new(format!("· {fields_txt}")).small(true).cut_words(true).height(m::LABEL_ROW);
                fields_sv = if let Some(c) = sub_ink { fields_sv.color(c) } else { fields_sv.dim(true) };
                let meta_row = div().flex().flex_row().items_center().gap(px(3.0)).w_full().child(div().flex_shrink_0().child(src_sv)).child(div().flex_1().min_w_0().child(fields_sv));

                let mut sub_sv = StringView::new(sub_line).small(true).cut(true).height(m::LABEL_ROW);
                sub_sv = if let Some(c) = sub_ink { sub_sv.color(c) } else { sub_sv.dim(true) };

                let card = olo_card_selectable(format!("vault-item-{}", item.item_id), selected, None, div().flex().flex_col().gap(px(3.0)).w_full().child(top_row).child(sub_sv).child(meta_row));
                let clickable = div()
                    .w_full()
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, cx| {
                            this.message(Msg::SelectVaultItem(item_id.clone()), cx);
                        }),
                    )
                    .child(card);
                list_col = list_col.child(clickable);
            }
            let (gutter_bg, _) = style::card_paper(&p);
            div().flex_1().min_h_0().w_full().child(ScrollView::new(&self.vault_items_scroll).border(true).background(gutter_bg).child(list_col)).into_element()
        };

        // Right well: Subagent Shares (selectable quiet cards, NO permanent Revoke buttons on healthy rows!
        // Titles and "Fields:" align identically across every card; Revoke Share lives in the footer!).
        let grants_well: Element = if self.vault.grants.is_empty() {
            factory_empty_well(
                "key",
                "No Subagent Shares Active",
                "Select a Lead Vault item and click Share with Subagent… to grant temporary, revocable access that flows into that subagent's Agent Screens.",
                avail_w < 460.0,
            )
        } else {
            let mut g_col = div().flex().flex_col().gap(px(m::STACK)).w_full().p(px(m::SPACING));
            for grant in &self.vault.grants {
                let gid = grant.grant_id.clone();
                let selected = self.selected_vault_grant.as_deref() == Some(grant.grant_id.as_str());
                let ttl_label = match grant.expires_at {
                    Some(exp) => {
                        let mins = ((exp - now).max(0) + 59_999) / 60_000;
                        if mins >= 60 { format!("{}h {}m left", mins / 60, mins % 60) } else { format!("{mins}m left") }
                    }
                    None => "Until revoked".into(),
                };
                let soon = grant.expires_at.is_some_and(|e| e - now < 15 * 60_000);
                let title_ink = if selected { Some(style::c(p.list_selected_item_text)) } else { None };
                let sub_ink = if selected { Some(style::c(p.list_selected_item_text).opacity(0.85)) } else { None };

                let mut title_sv = StringView::new(grant.item_title.clone()).bold(true).cut(true).height(m::LABEL_ROW);
                if let Some(c) = title_ink {
                    title_sv = title_sv.color(c);
                }

                // Line 1: Title starts at the exact same x on every card; TTL pill right-aligned.
                let top_row =
                    div().flex().flex_row().items_center().justify_between().gap(px(m::TIGHT)).w_full().child(div().flex_1().min_w_0().child(title_sv)).child(factory_pill(ttl_label, false, selected));

                // Line 2: "Fields: ..." starts at the exact same left x on every card; grantee + screen pills right-aligned!
                let scope_text = if grant.allowed_fields.is_empty() { "All fields".to_owned() } else { format!("Fields: {}", grant.allowed_fields.join(", ")) };
                let mut scope_sv = StringView::new(scope_text).small(true).cut_words(true).height(m::LABEL_ROW);
                scope_sv = if let Some(c) = sub_ink { scope_sv.color(c) } else { scope_sv.dim(true) };

                let mut right_pills = div().flex().flex_row().items_center().gap(px(4.0)).flex_shrink_0().child(factory_pill(grant.grantee_handle.clone(), true, selected));
                for sid in &grant.synced_screens {
                    right_pills = right_pills.child(factory_pill(format!("→ {sid}"), true, selected));
                }

                let bottom_row = div().flex().flex_row().items_center().justify_between().gap(px(m::TIGHT)).w_full().child(div().flex_1().min_w_0().child(scope_sv)).child(right_pills);

                let mut inner = div().flex().flex_col().gap(px(3.0)).w_full().child(top_row).child(bottom_row);
                if let Some(note) = &grant.note {
                    let mut note_sv = StringView::new(note.clone()).small(true).cut(true).height(m::LABEL_ROW);
                    note_sv = if let Some(c) = sub_ink { note_sv.color(c) } else { note_sv.dim(true) };
                    inner = inner.child(note_sv);
                }
                let card = olo_card_selectable(format!("vault-grant-{}", grant.grant_id), selected, soon.then_some(AMBER_WARN), inner);
                let clickable = div()
                    .w_full()
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, cx| {
                            this.message(Msg::SelectVaultGrant(gid.clone()), cx);
                        }),
                    )
                    .child(card);
                g_col = g_col.child(clickable);
            }
            let (gutter_bg, _) = style::card_paper(&p);
            div().flex_1().min_h_0().w_full().child(ScrollView::new(&self.vault_grants_scroll).border(true).background(gutter_bg).child(g_col)).into_element()
        };

        let mut lead_head_left = div().flex().flex_row().items_center().gap(px(m::TIGHT)).flex_shrink_0();
        if self.side_pane.alone() {
            lead_head_left = lead_head_left.child(ArrowButton::back("Show Agent Tree").on_click(cx.msg(Msg::ShowSidebar)));
        }
        let lead_vault_heading = if self.agents.is_empty() || self.vault.owner_handle.is_empty() { "Lead Vault".to_owned() } else { format!("Lead Vault ({owner})") };
        lead_head_left = lead_head_left.child(StringView::new(lead_vault_heading).bold(true).height(m::LABEL_ROW));

        let lead_pane = div()
            .flex()
            .flex_col()
            .gap(px(m::STACK))
            .flex_1()
            .min_w_0()
            .min_h_0()
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(m::SPACING))
                    .w_full()
                    .child(lead_head_left)
                    .child(StringView::new(items_count_lbl).small(true).dim(true).height(m::LABEL_ROW)),
            )
            .child(items_well);

        let shares_pane = div()
            .flex()
            .flex_col()
            .gap(px(m::STACK))
            .flex_1()
            .min_w_0()
            .min_h_0()
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(m::SPACING))
                    .w_full()
                    .child(StringView::new("Subagent Shares & Screen Flow").bold(true).height(m::LABEL_ROW))
                    .child(StringView::new(shares_count_lbl).small(true).dim(true).height(m::LABEL_ROW)),
            )
            .child(grants_well);

        let body_area: Element = if avail_w >= 620.0 {
            div().flex().flex_row().gap(px(GUTTER)).flex_1().min_h_0().w_full().child(lead_pane).child(shares_pane).into_element()
        } else {
            div().flex().flex_col().gap(px(m::SECTION)).flex_1().min_h_0().w_full().child(lead_pane).child(shares_pane).into_element()
        };

        let mut col = div().flex().flex_col().gap(px(m::STACK)).size_full();
        if self.sheet == InlineSheet::ShareVaultItem {
            col = col.child(self.build_share_vault_sheet(cx, &p));
        }
        if let Some(alert) = self.build_confirm_alert_for_tab(MainTab::Vault, cx) {
            col = col.child(alert);
        }

        let confirming_remove_item = matches!(self.pending_confirm, Some(ConfirmAction::RemoveVaultItem { .. }));
        let confirming_revoke_grant = matches!(self.pending_confirm, Some(ConfirmAction::RevokeVaultGrant { .. }));
        let updated_lbl = (!self.last_updated.is_empty()).then(|| format!("Updated {}", self.last_updated));
        let footer = if avail_w >= 640.0 {
            let mut right = div().flex().flex_row().items_center().gap(px(m::SPACING));
            if let Some(u) = updated_lbl {
                right = right.child(StringView::new(u).small(true).dim(true).height(m::LABEL_ROW));
            }
            right = right.child(Button::new("Refresh").on_click(cx.listener(|this, _, cx| this.refresh_live(cx))));
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(m::TIGHT))
                .w_full()
                .flex_shrink_0()
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(m::TIGHT))
                        .child(Button::new("Import from Passwords…").default(self.vault.items.is_empty()).on_click(cx.msg(Msg::OpenVaultImportDialog)))
                        .child(Button::new("Share with Subagent…").enabled(has_selection && has_subagents).on_click(cx.msg(Msg::OpenSheet(InlineSheet::ShareVaultItem))))
                        .child(Button::new("Remove Item").enabled(has_selection && !confirming_remove_item).on_click(cx.msg(Msg::RemoveSelectedVaultItem)))
                        .child(Button::new("Revoke Share").enabled(has_grant_selection && !confirming_revoke_grant).on_click(cx.msg(Msg::RevokeSelectedVaultGrant))),
                )
                .child(right)
        } else {
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(m::TIGHT))
                .w_full()
                .flex_shrink_0()
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(m::TIGHT))
                        .child(Button::new("Import…").small().on_click(cx.msg(Msg::OpenVaultImportDialog)))
                        .child(Button::new("Share…").small().enabled(has_selection && has_subagents).on_click(cx.msg(Msg::OpenSheet(InlineSheet::ShareVaultItem))))
                        .child(Button::new("Remove").small().enabled(has_selection && !confirming_remove_item).on_click(cx.msg(Msg::RemoveSelectedVaultItem)))
                        .child(Button::new("Revoke").small().enabled(has_grant_selection && !confirming_revoke_grant).on_click(cx.msg(Msg::RevokeSelectedVaultGrant))),
                )
                .child(Button::new("Refresh").small().on_click(cx.listener(|this, _, cx| this.refresh_live(cx))))
        };

        col.child(body_area).child(footer).into_element()
    }

    fn build_share_vault_sheet(&self, cx: &mut Cx<Self>, p: &olo_theme::Palette) -> Element {
        let item_title = self.selected_vault_item.as_deref().and_then(|id| self.vault.items.iter().find(|i| i.item_id == id)).map(|i| i.title.clone()).unwrap_or_else(|| "Selected Item".into());
        let grantees: Vec<SharedString> = self.subagent_handles().into_iter().map(SharedString::from).collect();
        let ttl_opts = vec![SharedString::from("15 minutes"), SharedString::from("30 minutes"), SharedString::from("1 hour"), SharedString::from("4 hours"), SharedString::from("Until revoked")];
        let inner = div()
            .flex()
            .flex_col()
            .gap(px(m::TIGHT))
            .w_full()
            .child(StringView::new(format!("Temporarily Share “{item_title}” with Subagent Vault")).bold(true).height(m::LABEL_ROW))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(m::SPACING))
                    .w_full()
                    .child(MenuField::new("vault-share-grantee", grantees, self.share_grantee_idx).label("Subagent:").on_change(cx.msg_with(|i: &usize| Msg::SelectShareGrantee(*i))))
                    .child(MenuField::new("vault-share-ttl", ttl_opts, self.share_ttl_idx).label("Expires:").on_change(cx.msg_with(|i: &usize| Msg::SelectShareTtl(*i)))),
            )
            .child(TextControl::new(cx, &self.sheet_field_a).label("Fields (opt):").divider(110.0))
            .child(TextControl::new(cx, &self.sheet_field_b).label("Reason (opt):").divider(110.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_end()
                    .gap(px(m::TIGHT))
                    .w_full()
                    .child(Button::new("Cancel").small().on_click(cx.msg(Msg::CloseSheet)))
                    .child(Button::new("Share Temporarily").small().on_click(cx.msg(Msg::SubmitSheet))),
            );
        olo_card("vault-share-sheet", Some(p.keyboard_navigation), Some(p.keyboard_navigation), inner)
    }

    fn build_fill_screen_vault_sheet(&self, cx: &mut Cx<Self>, p: &olo_theme::Palette, scr: &RemoteScreenInfo) -> Element {
        let items = self.vault_items_for_screen(scr);
        let item_labels: Vec<SharedString> = items.iter().map(|i| SharedString::from(i.title.clone())).collect();
        let chosen_item = items.get(self.fill_vault_item_idx).or_else(|| items.first());
        let fields: Vec<SharedString> = chosen_item
            .map(|i| if i.field_keys.is_empty() { vec![SharedString::from("password")] } else { i.field_keys.iter().map(|k| SharedString::from(k.clone())).collect() })
            .unwrap_or_else(|| vec![SharedString::from("password")]);
        let f_idx = self.fill_vault_field_idx.min(fields.len().saturating_sub(1));
        let owner = scr.assigned_agent.as_deref().unwrap_or("unassigned");
        let inner = div()
            .flex()
            .flex_col()
            .gap(px(m::TIGHT))
            .w_full()
            .child(StringView::new(format!("Fill Credential from {owner}'s Vault into {} (Zero Transcript Leak)", scr.name)).bold(true).height(m::LABEL_ROW))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(m::SPACING))
                    .w_full()
                    .child(
                        MenuField::new("screen-fill-item", item_labels, self.fill_vault_item_idx.min(items.len().saturating_sub(1)))
                            .label("Item:")
                            .on_change(cx.msg_with(|i: &usize| Msg::SelectFillVaultItem(*i))),
                    )
                    .child(MenuField::new("screen-fill-field", fields, f_idx).label("Field:").on_change(cx.msg_with(|i: &usize| Msg::SelectFillVaultField(*i)))),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_end()
                    .gap(px(m::TIGHT))
                    .w_full()
                    .child(Button::new("Cancel").small().on_click(cx.msg(Msg::CloseSheet)))
                    .child(Button::new("Fill Screen").small().on_click(cx.msg(Msg::SubmitSheet))),
            );
        olo_card("screen-fill-vault-sheet", Some(p.success), Some(p.success), inner)
    }

    // ---- Tab 3: Remote Host Token Pool (All Platforms) ---------------------

    fn ordered_pool_indices(&self) -> Vec<usize> {
        let mut idx: Vec<usize> = (0..self.pool.accounts.len()).collect();
        idx.sort_by(|&a, &b| {
            let pa = pool_account_priority(&self.pool.accounts[a]);
            let pb = pool_account_priority(&self.pool.accounts[b]);
            pa.cmp(&pb).then_with(|| self.pool.accounts[a].priority.cmp(&self.pool.accounts[b].priority))
        });
        idx
    }

    fn build_pool_tab(&mut self, cx: &mut Cx<Self>, avail_w: f32, avail_h: f32) -> Element {
        let p = theme::palette();
        let ordered_idx = self.ordered_pool_indices();
        let selected_real_idx = self.pool_list.state().single().and_then(|row| ordered_idx.get(row).copied());
        let selected_acc = selected_real_idx.and_then(|i| self.pool.accounts.get(i));
        let has_selection = selected_acc.is_some();
        let toggle_acc_label = match selected_acc {
            Some(a) if !a.enabled => "Resume Account",
            _ => "Pause Account",
        };

        let totals = format!("{} req/hr · {} tokens today", self.pool.total_requests_hour, format_tokens(self.pool.total_tokens_today));

        // Unified heading style: bold title left, live summary right, NO green dot contradicting warning state!
        let mut header_left = div().flex().flex_row().items_center().gap(px(m::TIGHT)).flex_shrink_0();
        if self.side_pane.alone() {
            header_left = header_left.child(ArrowButton::back("Show Agent Tree").on_click(cx.msg(Msg::ShowSidebar)));
        }
        header_left = header_left.child(StringView::new("Providers").bold(true).height(m::LABEL_ROW));

        let short_wide = avail_w >= 540.0 && avail_h < 300.0;
        let header = if short_wide {
            // In a horizontal third (~260pt tall): fold Providers heading + warning action + totals
            // into ONE compact top row so the Token Pool Accounts table keeps ample row height!
            let mut warn_chunk: Option<Element> = None;
            for prov in &self.providers {
                let cli = prov.cli;
                let retrying = self.agents.iter().filter(|a| a.cli == cli && matches!(a.state, AgentState::ProviderCapacity { .. } | AgentState::QuotaExhausted { .. })).count();
                let prov_warn = retrying > 0 || (!prov.use_token_pool && !prov.direct_signed_in);
                if prov_warn {
                    let detail = if retrying > 0 { format!("{} · {} retrying 503", prov.display_name, retrying) } else { format!("{} · not signed in", prov.display_name) };
                    warn_chunk = Some(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(m::TIGHT))
                            .child(status_mark_el(StatusMark::Warning, p.panel_background))
                            .child(StringView::new(detail).small(true).color(warning_ink_on(p.panel_background, &p)).height(m::CONTROL_HEIGHT))
                            .child(
                                Button::new(if prov.direct_signed_in { "Switch Account…" } else { "Sign In…" })
                                    .id(format!("prov-strip-login-{}", cli.as_str()))
                                    .small()
                                    .on_click(cx.msg(Msg::OpenProviderLoginDialog(cli))),
                            )
                            .into_element(),
                    );
                    break;
                }
            }
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(m::SPACING))
                .w_full()
                .flex_shrink_0()
                .child(div().flex().flex_row().items_center().gap(px(m::SPACING)).child(header_left).children(warn_chunk))
                .child(div().flex_shrink_0().child(StringView::new(totals).small(true).dim(true).height(m::LABEL_ROW)))
        } else {
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(m::SPACING))
                .w_full()
                .child(header_left)
                .child(div().flex_shrink_0().child(StringView::new(totals).small(true).dim(true).height(m::LABEL_ROW)))
        };

        // Per-harness Providers cards: 2×2 aligned grid at >=540×340, folded into top header on
        // horizontal thirds (<340pt tall), compact 1-column stack in vertical thirds, and problem card + summary in quarters!
        let providers_grid: Option<Element> = if !short_wide && !self.providers.is_empty() {
            let mut card_entries: Vec<(bool, Element, String)> = self
                .providers
                .iter()
                .map(|prov| {
                    let cli = prov.cli;
                    let can_login = matches!(cli, CliKind::Claude | CliKind::Codex | CliKind::Antigravity);
                    let retrying_agents = self.agents.iter().filter(|a| a.cli == cli && matches!(a.state, AgentState::ProviderCapacity { .. } | AgentState::QuotaExhausted { .. })).count();
                    let prov_warn = retrying_agents > 0 || (!prov.use_token_pool && !prov.direct_signed_in);
                    let mark = if prov_warn { StatusMark::Warning } else { StatusMark::Healthy };

                    // Top-right slot is ALWAYS m::CONTROL_HEIGHT (24pt) across every card so Antigravity & Pi align 100%!
                    let top_right: Element = if prov.supports_pool {
                        let mut controls = div().flex().flex_row().items_center().gap(px(m::TIGHT));
                        if !prov.use_token_pool && can_login {
                            let lbl = if prov.direct_signed_in { "Switch Account…" } else { "Sign In…" };
                            controls = controls.child(Button::new(lbl).id(format!("prov-login-{}", cli.as_str())).small().on_click(cx.msg(Msg::OpenProviderLoginDialog(cli))));
                        }
                        controls
                            .child(
                                CheckBox::new("Token Pool", prov.use_token_pool)
                                    .height(m::CONTROL_HEIGHT)
                                    .tip("Route this harness through the host Token Pool (restarts idle agents with verified resume).")
                                    .on_toggle(cx.msg_with(move |v: &bool| Msg::SetProviderPool(cli, *v))),
                            )
                            .into_element()
                    } else if can_login {
                        let lbl = if prov.direct_signed_in { "Switch Account…" } else { "Sign In…" };
                        div()
                            .h(px(m::CONTROL_HEIGHT))
                            .flex()
                            .items_center()
                            .child(Button::new(lbl).id(format!("prov-login-{}", cli.as_str())).small().on_click(cx.msg(Msg::OpenProviderLoginDialog(cli))))
                            .into_element()
                    } else {
                        div().h(px(m::CONTROL_HEIGHT)).into_element()
                    };

                    let top_row = div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(m::TIGHT))
                        .w_full()
                        .h(px(m::CONTROL_HEIGHT))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(m::TIGHT))
                                .child(status_mark_el(mark, p.panel_background))
                                .child(StringView::new(prov.display_name.clone()).bold(true).height(m::CONTROL_HEIGHT)),
                        )
                        .child(top_right);

                    let detail_text = if prov.use_token_pool {
                        let pool_cnt = self.pool.accounts.iter().filter(|a| a.enabled && provider_matches_cli(&a.provider, cli)).count();
                        match pool_cnt {
                            0 => "Pooled · add an account below".to_owned(),
                            1 => "Pooled · 1 active account".to_owned(),
                            n => format!("Pooled · {n} active accounts"),
                        }
                    } else {
                        let prefix = if !prov.supports_pool { "Direct only" } else { "Direct" };
                        let acct =
                            if prov.direct_signed_in { prov.direct_email.clone().or_else(|| prov.direct_detail.clone()).unwrap_or_else(|| "signed in".into()) } else { "not signed in on host".into() };
                        if retrying_agents > 0 {
                            let ag_s = if retrying_agents == 1 { "1 agent retrying 503".to_owned() } else { format!("{retrying_agents} agents retrying 503") };
                            format!("{prefix} · {acct} · {ag_s}")
                        } else {
                            format!("{prefix} · {acct}")
                        }
                    };
                    let detail_sv = if prov_warn {
                        StringView::new(detail_text).small(true).color(warning_ink_on(p.panel_background, &p)).cut(true).height(m::LABEL_ROW)
                    } else {
                        StringView::new(detail_text).small(true).dim(true).cut(true).height(m::LABEL_ROW)
                    };

                    let short_sum = if prov.use_token_pool { format!("{} (pooled)", prov.display_name) } else { format!("{} (direct)", prov.display_name) };
                    let card = olo_card(format!("prov-card-{}", cli.as_str()), prov_warn.then_some(AMBER_WARN), None, div().flex().flex_col().gap(px(4.0)).w_full().child(top_row).child(detail_sv));
                    (prov_warn, card, short_sum)
                })
                .collect();

            if avail_w >= 540.0 && card_entries.len() >= 4 {
                // Float warning/problem provider cards to top-left in the 2×2 grid, matching stacked layouts!
                card_entries.sort_by_key(|(warn, _, _)| if *warn { 0 } else { 1 });
                let mut iter = card_entries.into_iter().map(|(_, c, _)| c);
                let (c0, c1, c2, c3) = (iter.next().unwrap(), iter.next().unwrap(), iter.next().unwrap(), iter.next().unwrap());
                Some(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(m::STACK))
                        .w_full()
                        .flex_shrink_0()
                        .child(div().flex().flex_row().gap(px(m::STACK)).w_full().child(div().flex_1().min_w_0().child(c0)).child(div().flex_1().min_w_0().child(c1)))
                        .child(div().flex().flex_row().gap(px(m::STACK)).w_full().child(div().flex_1().min_w_0().child(c2)).child(div().flex_1().min_w_0().child(c3)))
                        .into_element(),
                )
            } else if avail_h >= 380.0 {
                // Tall narrow tile (e.g. vertical third): stack all 4 provider cards in 1 column, problem cards first!
                card_entries.sort_by_key(|(warn, _, _)| if *warn { 0 } else { 1 });
                let mut stack = div().flex().flex_col().gap(px(m::TIGHT)).w_full().flex_shrink_0();
                for (_, card, _) in card_entries {
                    stack = stack.child(card);
                }
                Some(stack.into_element())
            } else {
                // Tight quarter tile: always keep problem provider card(s) with Switch Account… + 1-line healthy summary!
                let mut stack = div().flex().flex_col().gap(px(m::TIGHT)).w_full().flex_shrink_0();
                let mut healthy_names = Vec::new();
                for (warn, card, short_sum) in card_entries {
                    if warn {
                        stack = stack.child(card);
                    } else {
                        healthy_names.push(short_sum);
                    }
                }
                if !healthy_names.is_empty() {
                    stack = stack.child(StringView::new(format!("Healthy: {}", healthy_names.join(" · "))).small(true).dim(true).cut_words(true).height(m::LABEL_ROW));
                }
                Some(stack.into_element())
            }
        } else {
            None
        };

        let active_count = self.pool.accounts.iter().filter(|a| a.enabled).count();
        let gw_status = if self.pool.running { format!("{active_count} of {} active · {}", self.pool.accounts.len(), self.pool.listen_addr) } else { "Gateway stopped".into() };
        let table_heading = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(m::SPACING))
            .w_full()
            .flex_shrink_0()
            .child(StringView::new("Token Pool Accounts").bold(true).height(m::LABEL_ROW))
            .child(StringView::new(gw_status).small(true).dim(true).height(m::LABEL_ROW));

        let body_area: Element = if self.pool.accounts.is_empty() {
            factory_empty_well("passwords", "No Token Pool Accounts", "Add Anthropic or OpenAI accounts to share across remote agents on this host.", avail_w < 460.0)
        } else {
            let inner_w = (avail_w - 60.0).max(220.0);
            let cols = if inner_w >= 560.0 {
                vec![
                    Column::new("Account", (inner_w - 404.0).max(150.0)),
                    Column::new("Provider", 80.0).fits_title(),
                    Column::new("Status", 82.0).fits_title(),
                    Column::new("Quota Left", 110.0).fits_title(),
                    Column::new("Req/hr", 60.0).right().fits_title(),
                    Column::new("Today", 70.0).right().fits_title(),
                ]
            } else if inner_w >= 390.0 {
                vec![
                    Column::new("Account", (inner_w - 254.0).max(110.0)),
                    Column::new("Status", 80.0).fits_title(),
                    Column::new("Quota Left", 104.0).fits_title(),
                    Column::new("Today", 68.0).right().fits_title(),
                ]
            } else {
                vec![Column::new("Account", (inner_w - 156.0).max(90.0)), Column::new("Status", 72.0).fits_title(), Column::new("Quota Left", 82.0).fits_title()]
            };
            let mode = cols.len();
            ColumnListView::new(cx, "pool-accounts-table", &self.pool_list, cols, ordered_idx.len(), move |this: &Self, cell: &mut Cell, g: &mut Painter| {
                let ordered = this.ordered_pool_indices();
                let Some(&real_i) = ordered.get(cell.row) else { return };
                let Some(acc) = this.pool.accounts.get(real_i) else { return };
                let p = theme::palette();
                let row_bg = if cell.selected { p.list_selected_background } else { p.document_background };
                let is_low = acc.enabled && (acc.status.eq_ignore_ascii_case("warning") || acc.quota_remaining_pct.is_some_and(|q| q <= 25.0));
                let is_err = acc.enabled && acc.status.eq_ignore_ascii_case("error");

                let paint_status = |cell: &mut Cell, g: &mut Painter, acc: &PoolAccountInfo| {
                    let (mark, status_lbl) = if !acc.enabled {
                        (StatusMark::Off, "Paused")
                    } else if is_err {
                        (StatusMark::Error, "Error")
                    } else if is_low {
                        (StatusMark::Warning, "Warning")
                    } else {
                        (StatusMark::Healthy, "Healthy")
                    };
                    let dot_x = cell.bounds.left() + px(m::CELL_INSET + 4.0);
                    paint_status_mark(g, point(dot_x, cell.bounds.center().y), 7.5, mark, row_bg);
                    let color = if cell.selected {
                        if is_low { warning_ink_on(row_bg, &p) } else { cell.text_color }
                    } else if is_err {
                        style::c(olo_theme::readable(p.failure, row_bg, 4.5))
                    } else if is_low {
                        warning_ink_on(row_bg, &p)
                    } else {
                        cell.text_color
                    };
                    let left = dot_x + px(8.0);
                    style::label_fit(
                        g,
                        left,
                        cell.bounds.center().y,
                        style::Align::Left,
                        status_lbl,
                        style::PLAIN_SIZE,
                        style::ui_font(FontWeight::NORMAL),
                        color,
                        (cell.bounds.right() - left - px(4.0)).max(px(0.0)),
                    );
                    cell.say(status_lbl);
                };
                let paint_quota = |cell: &mut Cell, g: &mut Painter, acc: &PoolAccountInfo| {
                    let pct = acc.quota_remaining_pct.unwrap_or(100.0).clamp(0.0, 100.0);
                    let low = pct <= 25.0;
                    let pct_str = format!("{pct:.0}%");
                    let pct_color = if cell.selected {
                        if low { warning_ink_on(row_bg, &p) } else { cell.text_color }
                    } else if low {
                        warning_ink_on(row_bg, &p)
                    } else {
                        cell.text_color
                    };
                    let num_right = cell.bounds.right() - px(m::CELL_INSET);
                    let num_b = style::label(g, num_right, cell.bounds.center().y, style::Align::Right, pct_str.clone(), style::PLAIN_SIZE, style::ui_font(FontWeight::NORMAL), pct_color);
                    let bar_left = cell.bounds.left() + px(m::CELL_INSET);
                    let bar_right = num_b.left() - px(6.0);
                    if bar_right - bar_left > px(18.0) {
                        let bar_rect = Bounds::from_corners(point(bar_left, cell.bounds.center().y - px(4.0)), point(bar_right, cell.bounds.center().y + px(4.0)));
                        let fill_c = if low { Some(style::c(AMBER_WARN)) } else { Some(style::neutral_bar(&p)) };
                        level_bar(g, bar_rect, pct / 100.0, fill_c, &p);
                    }
                    cell.say(pct_str);
                };

                match (mode, cell.column) {
                    (_, 0) => {
                        let tx = cell.bounds.left() + px(m::CELL_INSET);
                        let max_w = (cell.bounds.size.width - px(2.0 * m::CELL_INSET)).max(px(20.0));
                        let ui_f = style::ui_font(FontWeight::NORMAL);
                        let (line1, l1_color, line2) = if is_err {
                            (
                                acc.label.clone(),
                                if cell.selected { cell.text_color } else { style::c(olo_theme::readable(p.failure, row_bg, 4.5)) },
                                acc.last_error.clone().or_else(|| acc.email.clone()).unwrap_or_default(),
                            )
                        } else if is_low {
                            (acc.label.clone(), warning_ink_on(row_bg, &p), acc.last_error.clone().or_else(|| acc.email.clone()).unwrap_or_default())
                        } else {
                            (acc.label.clone(), cell.text_color, acc.email.clone().unwrap_or_default())
                        };
                        let y1 = cell.bounds.top() + px(12.0);
                        let y2 = cell.bounds.top() + px(26.0);
                        style::label_fit(g, tx, y1, style::Align::Left, line1.clone(), style::PLAIN_SIZE, ui_f, l1_color, max_w);
                        if !line2.is_empty() {
                            let l2_color = if cell.selected { cell.text_color.opacity(0.82) } else { style::secondary_text(&p) };
                            style::label_fit_words(g, tx, y2, style::Align::Left, line2.clone(), style::SMALL_SIZE, style::ui_font(FontWeight::NORMAL), l2_color, max_w);
                        }
                        cell.say(format!("{line1} {line2}"));
                    }
                    (6, 1) => cell.text_with(g, acc.provider.clone(), style::ui_font(FontWeight::NORMAL), if cell.selected { cell.text_color } else { style::secondary_text(&p) }),
                    (6, 2) | (4, 1) | (3, 1) => paint_status(cell, g, acc),
                    (6, 3) | (4, 2) | (3, 2) => paint_quota(cell, g, acc),
                    (6, 4) => cell.text(g, acc.requests_hour.to_string()),
                    (6, 5) | (4, 3) => cell.text(g, format_tokens(acc.tokens_today)),
                    _ => {}
                }
            })
            .row_height(36.0)
            .on_select(cx.msg(Msg::SelectPoolRow))
            .into_element()
        };

        let mut col = div().flex().flex_col().gap(px(m::STACK)).size_full().child(header).children(providers_grid);
        if !short_wide {
            col = col.child(table_heading);
        }
        if self.sheet == InlineSheet::AddPoolAccount {
            col = col.child(self.build_inline_sheet(cx, &p));
        }
        if let Some(alert) = self.build_confirm_alert_for_tab(MainTab::TokenPool, cx) {
            col = col.child(alert);
        }
        let confirming_remove_acc = matches!(self.pending_confirm, Some(ConfirmAction::RemovePoolAccount { .. }));
        let updated_lbl = (!self.last_updated.is_empty()).then(|| format!("Updated {}", self.last_updated));
        let short_toggle_lbl = match selected_acc {
            Some(a) if !a.enabled => "Resume",
            _ => "Pause",
        };
        let footer = if avail_w >= 540.0 {
            let mut right = div().flex().flex_row().items_center().gap(px(m::SPACING));
            if let Some(u) = updated_lbl {
                right = right.child(StringView::new(u).small(true).dim(true).height(m::LABEL_ROW));
            }
            right = right.child(Button::new("Refresh").on_click(cx.listener(|this, _, cx| this.refresh_live(cx))));
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(m::TIGHT))
                .w_full()
                .flex_shrink_0()
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(m::TIGHT))
                        .child(Button::new("Add Account…").default(self.pool.accounts.is_empty()).on_click(cx.msg(Msg::OpenSheet(InlineSheet::AddPoolAccount))))
                        .child(Button::new(toggle_acc_label).enabled(has_selection).on_click(cx.msg(Msg::TogglePoolAccount)))
                        .child(Button::new("Remove Account").enabled(has_selection && !confirming_remove_acc).on_click(cx.msg(Msg::RemovePoolAccount))),
                )
                .child(right)
        } else {
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(m::TIGHT))
                .w_full()
                .flex_shrink_0()
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(m::TIGHT))
                        .child(Button::new("Add…").small().on_click(cx.msg(Msg::OpenSheet(InlineSheet::AddPoolAccount))))
                        .child(Button::new(short_toggle_lbl).small().enabled(has_selection).on_click(cx.msg(Msg::TogglePoolAccount)))
                        .child(Button::new("Remove").small().enabled(has_selection && !confirming_remove_acc).on_click(cx.msg(Msg::RemovePoolAccount))),
                )
                .child(Button::new("Refresh").small().on_click(cx.listener(|this, _, cx| this.refresh_live(cx))))
        };

        col.child(div().flex_1().min_h_0().w_full().child(body_area)).child(footer).into_element()
    }

    // ---- Tab 4: Remote Host Agent Screens (All Platforms) ------------------

    fn build_screens_tab(&mut self, cx: &mut Cx<Self>, avail_w: f32, avail_h: f32) -> Element {
        let p = theme::palette();
        let selected = self.current_screen();
        let running = selected.as_ref().is_some_and(|s| s.running);
        let running_count = self.screens.iter().filter(|s| s.running).count();
        let count_lbl = format!("{running_count} running · {} total", self.screens.len());

        let mut scr_head_left = div().flex().flex_row().items_center().gap(px(m::TIGHT)).flex_shrink_0();
        if self.side_pane.alone() {
            scr_head_left = scr_head_left.child(ArrowButton::back("Show Agent Tree").on_click(cx.msg(Msg::ShowSidebar)));
        }
        scr_head_left = scr_head_left.child(StringView::new("Remote Agent Screens").bold(true).height(m::LABEL_ROW));
        let header =
            div().flex().flex_row().items_center().justify_between().gap(px(m::SPACING)).w_full().child(scr_head_left).child(StringView::new(count_lbl).small(true).dim(true).height(m::LABEL_ROW));

        let list_w = if avail_w >= 620.0 { 228.0 } else { (avail_w - 24.0).max(160.0) };
        let scr_cols = vec![Column::new("Screen", (list_w - 22.0).max(110.0))];
        let screen_list_view = ColumnListView::new(cx, "remote-screens-list", &self.screen_list, scr_cols, self.screens.len(), move |this: &Self, cell: &mut Cell, g: &mut Painter| {
            let Some(scr) = this.screens.get(cell.row) else { return };
            let p = theme::palette();
            let x0 = cell.bounds.left() + px(m::CELL_INSET);
            let y1 = cell.bounds.top() + px(13.0);
            olo_kit::widgets::paint_light(g, point(x0 + px(4.0), y1), 8.0, if scr.running { Light::On } else { Light::Off });
            let tx = x0 + px(14.0);
            let max_w = (cell.bounds.right() - tx - px(m::CELL_INSET)).max(px(20.0));
            style::label_fit(g, tx, y1, style::Align::Left, scr.name.clone(), style::PLAIN_SIZE, style::ui_font(FontWeight::BOLD), cell.text_color, max_w);
            let sub = format!("{} · {}×{}{}", scr.screen_id, scr.width, scr.height, scr.assigned_agent.as_deref().map(|a| format!(" · {a}")).unwrap_or_else(|| " · unassigned".into()));
            style::label_fit(
                g,
                tx,
                cell.bounds.top() + px(28.0),
                style::Align::Left,
                sub.clone(),
                style::SMALL_SIZE,
                style::ui_font(FontWeight::NORMAL),
                if cell.selected { cell.text_color.opacity(0.85) } else { style::secondary_text(&p) },
                max_w,
            );
            cell.say(format!("{} {}", scr.name, sub));
        })
        .no_header()
        .row_height(40.0)
        .empty_text("No remote screens yet.")
        .on_select(cx.msg(Msg::SelectScreenRow));

        let preview: Element = if let Some(scr) = &selected {
            let app_caption = scr.active_app.clone().unwrap_or_else(|| if scr.running { "Desktop idle".into() } else { "Screen stopped".into() });
            let frame_key = self.screen_frame.as_ref().map(|f| (f.screen_id.clone(), f.width, f.height));
            let frame_canvas = cx
                .canvas(move |this, g, b| {
                    let p = theme::palette();
                    let inner = style::inset(g, b, 2.0);
                    // Letterbox in panel_background (never near-black blending into dark screen content!)
                    style::fill_rect(g, inner, style::c(p.panel_background));
                    if let Some(frame) = &this.screen_frame {
                        let pad = 6.0;
                        let avail_w = (f32::from(inner.size.width) - pad * 2.0).max(1.0);
                        let avail_h = (f32::from(inner.size.height) - pad * 2.0).max(1.0);
                        let scale = (avail_w / frame.width as f32).min(avail_h / frame.height as f32);
                        let dw = (frame.width as f32 * scale).round().max(1.0);
                        let dh = (frame.height as f32 * scale).round().max(1.0);
                        let rect = style::snap_centred(g, inner.center(), dw, dh);
                        this.screen_draw_bounds.set(Some(rect));
                        let _ = g.paint_image(rect, Corners::default(), frame.image.clone(), 0, false);
                        // Crisp 1pt bezel separating the remote screen from the letterbox!
                        let bezel = style::c(olo_theme::mix(p.panel_background, p.panel_text, 0.28));
                        style::frame_rect(g, rect, bezel);
                    } else {
                        this.screen_draw_bounds.set(None);
                        style::label(
                            g,
                            inner.center().x,
                            inner.center().y,
                            style::Align::Center,
                            "No frame captured yet — click Refresh.",
                            style::PLAIN_SIZE,
                            style::ui_font(FontWeight::NORMAL),
                            style::secondary_text(&p),
                        );
                    }
                    style::sunken(g, b, &p, false);
                })
                .paint_key(style::key((&scr.screen_id, scr.running, frame_key)))
                .size_full()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, e: &olo_kit::MouseDownEvent, cx| {
                        if let Some(rect) = this.screen_draw_bounds.get()
                            && rect.contains(&e.position)
                            && let Some(scr) = this.current_screen()
                        {
                            let nx = (f32::from(e.position.x - rect.left()) / f32::from(rect.size.width).max(1.0)) * scr.width as f32;
                            let ny = (f32::from(e.position.y - rect.top()) / f32::from(rect.size.height).max(1.0)) * scr.height as f32;
                            this.message(Msg::ScreenClick(nx, ny), cx);
                        }
                    }),
                );

            // Drop repeated resolution/agent pills already shown in the list; show scale & vault sync cleanly right-aligned!
            let scr_vault_count = self.vault_items_for_screen(scr).len();
            let right_meta = match scr_vault_count {
                0 => format!("{}% scale", scr.scale_pct),
                1 => format!("{}% scale · 1 vault item", scr.scale_pct),
                n => format!("{}% scale · {n} vault items", scr.scale_pct),
            };
            let info_bar = div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(m::TIGHT))
                .w_full()
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(m::TIGHT))
                        .child(light(if scr.running { Light::On } else { Light::Off }))
                        .child(StringView::new(scr.name.clone()).bold(true).height(m::LABEL_ROW)),
                )
                .child(StringView::new(right_meta).small(true).dim(true).height(m::LABEL_ROW));
            let show_preview = avail_h >= 220.0;
            if show_preview {
                let show_info = avail_w >= 620.0 || avail_h >= 350.0;
                let info_card = olo_card(
                    "screen-info-card",
                    None,
                    None,
                    div().flex().flex_col().gap(px(2.0)).w_full().child(info_bar).child(StringView::new(app_caption).small(true).dim(true).cut_words(true).height(m::LABEL_ROW)),
                );
                div()
                    .flex()
                    .flex_col()
                    .gap(px(m::STACK))
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .children(show_info.then_some(info_card))
                    .child(div().flex_1().min_h_0().w_full().child(frame_canvas))
                    .into_element()
            } else {
                // Below minimum preview height (e.g. horizontal third), keep a crisp 2-line info card
                // so it never overlaps the footer or shrinks the remote preview into an unreadable strip.
                let expanded_card = olo_card_compact(
                    "screen-info-compact",
                    None,
                    None,
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .w_full()
                        .child(info_bar)
                        .child(StringView::new(format!("{app_caption} · Make the window taller to view live preview.")).small(true).dim(true).cut_words(true).height(m::LABEL_ROW)),
                );
                div().flex().flex_col().flex_1().min_w_0().min_h_0().child(expanded_card).into_element()
            }
        } else {
            factory_empty_well("screenshot", "No Remote Screen Selected", "Create a headless virtual screen on this host to view and drive remote GUI apps or browsers.", avail_w < 460.0)
        };

        let content: Element = if avail_w >= 620.0 {
            div().flex().flex_row().gap(px(GUTTER)).flex_1().min_h_0().w_full().child(div().w(px(list_w)).flex_shrink_0().h_full().child(screen_list_view)).child(preview).into_element()
        } else {
            let list_h = if avail_h >= 350.0 { 110.0 } else { 86.0 };
            div().flex().flex_col().gap(px(m::STACK)).flex_1().min_h_0().w_full().child(div().h(px(list_h)).w_full().flex_shrink_0().child(screen_list_view)).child(preview).into_element()
        };

        let has_screen_vault = selected.as_ref().is_some_and(|s| !self.vault_items_for_screen(s).is_empty());
        let mut col = div().flex().flex_col().gap(px(m::STACK)).size_full().child(header);
        if matches!(self.sheet, InlineSheet::PasteSecret | InlineSheet::NewScreen) {
            col = col.child(self.build_inline_sheet(cx, &p));
        } else if self.sheet == InlineSheet::FillScreenVault
            && let Some(scr) = &selected
        {
            col = col.child(self.build_fill_screen_vault_sheet(cx, &p, scr));
        }
        if let Some(alert) = self.build_confirm_alert_for_tab(MainTab::Screens, cx) {
            col = col.child(alert);
        }
        let confirming_stop_screen = matches!(self.pending_confirm, Some(ConfirmAction::StopScreen { .. }));
        let updated_lbl = (!self.last_updated.is_empty()).then(|| format!("Updated {}", self.last_updated));
        let footer = if avail_w >= 620.0 {
            let mut right = div().flex().flex_row().items_center().gap(px(m::SPACING));
            if let Some(u) = updated_lbl {
                right = right.child(StringView::new(u).small(true).dim(true).height(m::LABEL_ROW));
            }
            right = right.child(Button::new("Refresh").enabled(selected.is_some()).on_click(cx.msg(Msg::RefreshScreen)));
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(m::TIGHT))
                .w_full()
                .flex_shrink_0()
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(m::TIGHT))
                        .child(Button::new("New Screen…").default(self.screens.is_empty()).on_click(cx.msg(Msg::OpenSheet(InlineSheet::NewScreen))))
                        .child(Button::new("Fill Vault…").enabled(running && has_screen_vault).on_click(cx.msg(Msg::OpenSheet(InlineSheet::FillScreenVault))))
                        .child(Button::new("Paste Secret…").enabled(running).on_click(cx.msg(Msg::OpenSheet(InlineSheet::PasteSecret))))
                        .child(Button::new("Stop Screen").enabled(running && !confirming_stop_screen).on_click(cx.msg(Msg::StopSelectedScreen))),
                )
                .child(right)
        } else {
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(m::TIGHT))
                .w_full()
                .flex_shrink_0()
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(m::TIGHT))
                        .child(Button::new("New…").small().on_click(cx.msg(Msg::OpenSheet(InlineSheet::NewScreen))))
                        .child(Button::new("Fill Vault…").small().enabled(running && has_screen_vault).on_click(cx.msg(Msg::OpenSheet(InlineSheet::FillScreenVault))))
                        .child(Button::new("Stop").small().enabled(running && !confirming_stop_screen).on_click(cx.msg(Msg::StopSelectedScreen))),
                )
                .child(Button::new("Refresh").small().enabled(selected.is_some()).on_click(cx.msg(Msg::RefreshScreen)))
        };

        col.child(content).child(footer).into_element()
    }

    fn build_inline_sheet(&self, cx: &mut Cx<Self>, p: &olo_theme::Palette) -> Element {
        let (title, label_a, label_b, submit_lbl) = match self.sheet {
            InlineSheet::PasteSecret => ("Paste Secret Directly into Remote Screen (Zero Agent Leak)", "op:// Reference:", None, "Paste Secret"),
            InlineSheet::AddPoolAccount => ("Add Remote Token Pool Account", "Provider:", Some("Label / Email:"), "Add Account"),
            InlineSheet::NewScreen => ("Start New Remote Agent Screen", "Screen Name:", Some("Assign Agent (opt):"), "Start Screen"),
            InlineSheet::None | InlineSheet::ShareVaultItem | InlineSheet::FillScreenVault => return div().into_element(),
        };
        let mut inner = div()
            .flex()
            .flex_col()
            .gap(px(m::TIGHT))
            .w_full()
            .child(StringView::new(title).bold(true).height(m::LABEL_ROW))
            .child(TextControl::new(cx, &self.sheet_field_a).label(label_a).divider(126.0));
        if let Some(lb) = label_b {
            inner = inner.child(TextControl::new(cx, &self.sheet_field_b).label(lb).divider(126.0));
        }
        inner = inner.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_end()
                .gap(px(m::TIGHT))
                .w_full()
                .child(Button::new("Cancel").small().on_click(cx.msg(Msg::CloseSheet)))
                .child(Button::new(submit_lbl).small().on_click(cx.msg(Msg::SubmitSheet))),
        );
        olo_card("inline-sheet-card", Some(p.keyboard_navigation), Some(p.keyboard_navigation), inner)
    }
}

impl View for FactoryApp {
    type Message = Msg;

    fn save_state(&mut self, _cx: &mut Cx<Self>) -> Option<String> {
        let saved = SavedWindowState {
            host_id: self.config.active_host_id.clone(),
            tree_id: self.active_tree.clone(),
            agent_handle: self.selected_agent.clone(),
            tab: self.tab,
            sidebar_width: Some(self.side_pane.width()),
            sidebar_collapsed: self.side_pane.collapsed(),
        };
        serde_json::to_string(&saved).ok()
    }

    fn command(&mut self, command: &str, cx: &mut Cx<Self>) -> bool {
        if olo_kit::app_menu::run(command, cx) {
            return true;
        }
        match command {
            "host.manage" | "host.edit" => self.message(Msg::OpenManageHosts, cx),
            "host.setup" | "host.add" => self.message(Msg::OpenSetupWizard(false), cx),
            "host.deprovision" => self.message(Msg::OpenDeprovisionWizard, cx),
            "agy.login" => self.message(Msg::OpenProviderLoginDialog(CliKind::Antigravity), cx),
            "vault.import" => self.message(Msg::OpenVaultImportDialog, cx),
            "lead.launch" => self.message(Msg::OpenLaunchLeadDialog, cx),
            "refresh" => self.refresh_live(cx),
            "close" | "quit" => cx.close_window(),
            "sidebar" => {
                self.side_pane.toggle();
                self.persist_profile();
                cx.invalidate();
            }
            "tab.agent" => self.message(Msg::SelectTab(0), cx),
            "tab.board" => self.message(Msg::SelectTab(1), cx),
            "tab.vault" => self.message(Msg::SelectTab(2), cx),
            "tab.pool" => self.message(Msg::SelectTab(3), cx),
            "tab.screens" => self.message(Msg::SelectTab(4), cx),
            "theme.light" => self.message(Msg::ToggleStandaloneTheme(ThemeMode::Light), cx),
            "theme.dark" => self.message(Msg::ToggleStandaloneTheme(ThemeMode::Dark), cx),
            "tree.up" => {
                if let Some(tid) = self.active_tree.clone() {
                    self.run_daemon_action(Request::TreeUp { tree_id: tid, tag: None, stagger_ms: Some(2_000) }, "Tree started.", cx);
                }
            }
            "tree.pause" => {
                if let Some(tid) = self.active_tree.clone() {
                    let selector = TargetSelector { tree_id: tid, ..Default::default() };
                    self.run_daemon_action(Request::TreeDrain { selector, pause_only: true, timeout_secs: 60, message: None }, "Tree paused.", cx);
                }
            }
            "tree.drain" => {
                if let Some(tid) = self.active_tree.clone() {
                    let selector = TargetSelector { tree_id: tid, ..Default::default() };
                    self.run_daemon_action(Request::TreeDrain { selector, pause_only: false, timeout_secs: 60, message: None }, "Tree draining.", cx);
                }
            }
            "tree.restore" => {
                if let Some(tid) = self.active_tree.clone() {
                    let selector = TargetSelector { tree_id: tid, ..Default::default() };
                    self.run_daemon_action(Request::TreeRestore { selector, swap_account: BTreeMap::new(), stagger_ms: Some(2_000), message: None }, "Tree restored.", cx);
                }
            }
            "board.complete" => self.message(Msg::CompleteSelectedBoardEntry, cx),
            "tree.adopt" => self.message(Msg::AdoptFork, cx),
            "agent.start" => self.message(Msg::StartAgent, cx),
            "agent.stop" => self.message(Msg::StopAgent, cx),
            "agent.fork" => self.message(Msg::ForkAgent, cx),
            "agent.compact" => self.message(Msg::CompactAgent, cx),
            "agent.keep_going" => {
                let next = !self.current_agent().is_some_and(|a| a.keep_going);
                self.message(Msg::ToggleAgentKeepGoing(next), cx);
            }
            "agent.auto_approve" => {
                let next = !self.current_agent().is_some_and(|a| a.auto_approve);
                self.message(Msg::ToggleAgentAutoApprove(next), cx);
            }
            "agent.full_permissions" => {
                let next = !self.current_agent().is_some_and(|a| a.full_permissions);
                self.message(Msg::ToggleAgentFullPermissions(next), cx);
            }
            "effort.low" => self.message(Msg::SetEffort(Effort::Low), cx),
            "effort.medium" => self.message(Msg::SetEffort(Effort::Medium), cx),
            "effort.high" => self.message(Msg::SetEffort(Effort::High), cx),
            "effort.xhigh" => self.message(Msg::SetEffort(Effort::XHigh), cx),
            "effort.max" => self.message(Msg::SetEffort(Effort::Max), cx),
            _ => return false,
        }
        true
    }

    fn message(&mut self, msg: Msg, cx: &mut Cx<Self>) {
        match msg {
            Msg::SelectHost(i) => {
                if let Some(h) = self.config.hosts.get(i).cloned() {
                    if self.demo_mode {
                        self.config.active_host_id = Some(h.id);
                        cx.invalidate();
                    } else {
                        self.connect_host(&h.id, cx);
                    }
                }
            }
            Msg::SelectTree(i) => {
                if let Some(t) = self.trees.get(i).cloned() {
                    self.active_tree = Some(t.tree_id);
                    self.persist_profile();
                    self.refresh_live(cx);
                }
            }
            Msg::SelectAgentRow => {
                let ordered = self.ordered_agents();
                let picked = self.agent_list.state().single().and_then(|idx| ordered.get(idx)).map(|(a, _)| a.handle.clone());
                if let Some(handle) = picked {
                    self.selected_agent = Some(handle);
                    self.side_pane.show_rest();
                    self.sync_terminal_for_selected(cx);
                    cx.invalidate();
                }
            }
            Msg::SelectTab(i) => {
                self.tab = MainTab::from_index(i);
                self.sheet = InlineSheet::None;
                self.pending_confirm = None;
                if self.tab == MainTab::Screens && self.screen_frame.is_none() {
                    self.load_selected_screen_frame(cx);
                }
                cx.invalidate();
            }
            Msg::PaneMoved => {
                self.persist_profile();
                cx.invalidate();
            }
            Msg::ShowSidebar => {
                self.side_pane.show_pane();
                cx.invalidate();
            }
            Msg::OpenManageHosts => {
                let hosts = self.config.hosts.clone();
                let active_id = self.config.active_host_id.clone();
                let connected_id = if self.demo_mode || self.conn.is_some() { self.connected_host_id.clone() } else { None };
                let connecting = self.connecting;
                let connection_error = self.connection_error.clone();
                let user = self.config.user.clone();
                let messenger = cx.messenger();
                ManageHostsDialog::open(
                    hosts,
                    active_id,
                    connected_id,
                    connecting,
                    connection_error,
                    user,
                    Arc::new(move |hosts, active, u, reconnect| {
                        messenger.send(Msg::HostsUpdated(hosts, active, u, reconnect));
                    }),
                );
            }
            Msg::OpenSetupWizard(default_local) => {
                let user = self.config.user.clone();
                let messenger = cx.messenger();
                HostSetupWizard::open(
                    user,
                    default_local,
                    Arc::new(move |h, u| {
                        messenger.send(Msg::HostSaved(h, u));
                    }),
                );
            }
            Msg::OpenDeprovisionWizard => {
                let host = self.config.active_host_id.as_deref().and_then(|id| self.config.hosts.iter().find(|h| h.id == id)).or_else(|| self.config.hosts.first()).cloned();
                if let Some(h) = host {
                    let can_remove_entry = !h.is_local() && self.config.hosts.len() > 1;
                    let messenger = cx.messenger();
                    HostDeprovisionWizard::open(
                        h,
                        can_remove_entry,
                        Arc::new(move |id| {
                            messenger.send(Msg::HostDeprovisioned(id));
                        }),
                    );
                }
            }
            Msg::HostsUpdated(hosts, active_id, user, reconnect) => {
                self.config.hosts = hosts;
                self.config.active_host_id = active_id.clone();
                self.config.user = user;
                let _ = save_config(&self.config);
                if reconnect && !self.demo_mode {
                    if let Some(hid) = active_id {
                        self.connect_host(&hid, cx);
                    } else {
                        self.conn = None;
                        self.connected_host_id = None;
                    }
                }
                cx.invalidate();
            }
            Msg::HostSaved(host, user) => {
                self.config.user = user;
                if let Some(existing) = self.config.hosts.iter_mut().find(|h| h.id == host.id || (host.is_local() && h.is_local())) {
                    *existing = host.clone();
                } else {
                    self.config.hosts.push(host.clone());
                }
                self.config.active_host_id = Some(host.id.clone());
                let _ = save_config(&self.config);
                if !self.demo_mode {
                    self.connect_host(&host.id, cx);
                }
                cx.invalidate();
            }
            Msg::HostDeprovisioned(host_id) => {
                let is_local = self.config.hosts.iter().find(|h| h.id == host_id).is_some_and(HostEntry::is_local);
                if !is_local && self.config.hosts.len() > 1 {
                    self.config.hosts.retain(|h| h.id != host_id);
                }
                if self.connected_host_id.as_deref() == Some(host_id.as_str()) {
                    self.conn = None;
                    self.connected_host_id = None;
                    self.trees.clear();
                    self.agents.clear();
                    self.board.clear();
                    self.jobs.clear();
                }
                if self.config.active_host_id.as_deref() == Some(host_id.as_str()) && !is_local {
                    self.config.active_host_id = self.config.hosts.first().map(|h| h.id.clone());
                }
                let _ = save_config(&self.config);
                if !self.demo_mode
                    && !is_local
                    && let Some(hid) = self.config.active_host_id.clone()
                {
                    self.connect_host(&hid, cx);
                }
                self.toast = Some(("Host deprovisioned and restored cleanly.".into(), false));
                cx.invalidate();
            }
            Msg::OpenProviderLoginDialog(cli) => {
                let conn = if self.demo_mode { None } else { self.conn.clone() };
                if !self.demo_mode && conn.is_none() {
                    self.toast = Some(("Connect to a Factory host before signing in to a provider.".into(), true));
                    cx.invalidate();
                    return;
                }
                let current = self
                    .providers
                    .iter()
                    .find(|p| p.cli == cli)
                    .map(|p| AgyAuthStatus {
                        cli_available: p.cli_available,
                        signed_in: p.direct_signed_in,
                        email: p.direct_email.clone(),
                        auth_method: None,
                        expires_at: None,
                        detail: p.direct_detail.clone(),
                    })
                    .unwrap_or_else(|| self.agy_auth.clone());
                let active_host = self.config.active_host_id.as_deref().and_then(|id| self.config.hosts.iter().find(|h| h.id == id)).or_else(|| self.config.hosts.first());
                let host_label = active_host.map(|h| h.label.clone()).unwrap_or_else(|| "this host".into());
                let is_local = active_host.is_none_or(|h| h.address.trim().eq_ignore_ascii_case("local"));
                let messenger = cx.messenger();
                AgyLoginDialog::open_for_provider(
                    cli,
                    host_label,
                    is_local,
                    conn,
                    current,
                    Arc::new(move |c, status| {
                        messenger.send(Msg::ProviderAuthUpdated(c, status));
                    }),
                );
            }
            Msg::ProviderAuthUpdated(cli, status) => {
                let email = status.email.clone().unwrap_or_else(|| "authenticated".into());
                if cli == CliKind::Antigravity {
                    self.agy_auth = status.clone();
                }
                if let Some(p) = self.providers.iter_mut().find(|p| p.cli == cli) {
                    p.direct_signed_in = status.signed_in;
                    p.direct_email = status.email;
                    p.direct_detail = status.detail;
                }
                self.toast = Some((format!("{} host account updated ({email}) — live agents restarting with verified resume.", cli_short(cli)), false));
                if !self.demo_mode {
                    self.refresh_live(cx);
                } else {
                    cx.invalidate();
                }
            }
            Msg::SetProviderPool(cli, enabled) => {
                if self.demo_mode {
                    if let Some(p) = self.providers.iter_mut().find(|p| p.cli == cli)
                        && p.supports_pool
                    {
                        p.use_token_pool = enabled;
                    }
                    let mode_s = if enabled { "Token Pool enabled" } else { "switched to direct host sign-in" };
                    self.toast = Some((format!("{} {mode_s} — live agents auto-restarting with verified resume.", cli_short(cli)), false));
                    cx.invalidate();
                } else {
                    self.run_daemon_action(Request::ProviderSetPoolEnabled { cli, enabled }, "Provider pool setting updated; live agents restarting seamlessly with verified resume.", cx);
                }
            }
            Msg::OpenLaunchLeadDialog => {
                let conn = if self.demo_mode { None } else { self.conn.clone() };
                if !self.demo_mode && conn.is_none() {
                    self.toast = Some(("Connect to a Factory host before launching a lead agent.".into(), true));
                    cx.invalidate();
                    return;
                }
                let tree = self.active_tree.clone().unwrap_or_else(|| "shiftup-v2".into());
                let cwd = self.trees.iter().find(|t| t.tree_id == tree).map(|t| t.root_cwd.clone()).unwrap_or_else(|| "/home/olo-agent-factory/src/project".into());
                let messenger = cx.messenger();
                LaunchLeadDialog::open(
                    conn,
                    tree,
                    cwd,
                    Arc::new(move |view| {
                        messenger.send(Msg::LeadLaunched(Box::new(view)));
                    }),
                );
            }
            Msg::LeadLaunched(view) => {
                let handle = view.handle.clone();
                let full_s = if view.full_permissions { " (full permissions)" } else { "" };
                self.selected_agent = Some(handle.clone());
                self.agents.retain(|a| a.handle != handle);
                self.agents.insert(0, *view);
                self.toast = Some((format!("Launched lead agent {handle}{full_s}."), false));
                if !self.demo_mode {
                    self.refresh_live(cx);
                } else {
                    cx.invalidate();
                }
            }
            Msg::ToggleAgentAutoApprove(val) => {
                let Some(agent) = self.current_agent() else { return };
                if self.demo_mode {
                    if let Some(a) = self.agents.iter_mut().find(|a| a.handle == agent.handle) {
                        a.auto_approve = val;
                    }
                    self.toast = Some((format!("Auto Approve {} for {}.", if val { "enabled" } else { "disabled" }, agent.handle), false));
                    cx.invalidate();
                } else {
                    self.run_daemon_action(
                        Request::AgentSetAssist {
                            tree_id: agent.tree_id,
                            handle: agent.handle,
                            auto_approve: Some(val),
                            keep_going: None,
                            full_permissions: None,
                            allow_sudo: None,
                            keep_going_message: None,
                        },
                        if val { "Auto Approve enabled." } else { "Auto Approve disabled." },
                        cx,
                    );
                }
            }
            Msg::ToggleAgentKeepGoing(val) => {
                let Some(agent) = self.current_agent() else { return };
                if self.demo_mode {
                    if let Some(a) = self.agents.iter_mut().find(|a| a.handle == agent.handle) {
                        a.keep_going = val;
                    }
                    self.toast = Some((format!("Keep It Going {} for {}.", if val { "enabled" } else { "disabled" }, agent.handle), false));
                    cx.invalidate();
                } else {
                    self.run_daemon_action(
                        Request::AgentSetAssist {
                            tree_id: agent.tree_id,
                            handle: agent.handle,
                            auto_approve: None,
                            keep_going: Some(val),
                            full_permissions: None,
                            allow_sudo: None,
                            keep_going_message: None,
                        },
                        if val { "Keep It Going enabled." } else { "Keep It Going disabled." },
                        cx,
                    );
                }
            }
            Msg::ToggleAgentFullPermissions(val) => {
                let Some(agent) = self.current_agent() else { return };
                if self.demo_mode {
                    if let Some(a) = self.agents.iter_mut().find(|a| a.handle == agent.handle) {
                        a.full_permissions = val;
                    }
                    self.toast = Some((format!("Full Permissions {} for {} — restarting with verified resume.", if val { "enabled" } else { "disabled" }, agent.handle), false));
                    cx.invalidate();
                } else {
                    self.run_daemon_action(
                        Request::AgentSetAssist {
                            tree_id: agent.tree_id,
                            handle: agent.handle,
                            auto_approve: None,
                            keep_going: None,
                            full_permissions: Some(val),
                            allow_sudo: None,
                            keep_going_message: None,
                        },
                        "Full permissions updated; restarting agent seamlessly with verified resume.",
                        cx,
                    );
                }
            }
            Msg::OpenVaultImportDialog => {
                let conn = if self.demo_mode { None } else { self.conn.clone() };
                if !self.demo_mode && conn.is_none() {
                    self.toast = Some(("Connect to a Factory host before importing vault items.".into(), true));
                    cx.invalidate();
                    return;
                }
                let tree_id = self.active_tree.clone().unwrap_or_else(|| "shiftup-v2".into());
                let messenger = cx.messenger();
                VaultImportDialog::open(
                    conn,
                    tree_id,
                    Arc::new(move |item| {
                        messenger.send(Msg::VaultItemImported(item));
                    }),
                );
            }
            Msg::VaultItemImported(item) => {
                let title = item.title.clone();
                self.selected_vault_item = Some(item.item_id.clone());
                self.vault.items.retain(|i| i.item_id != item.item_id);
                self.vault.items.insert(0, item);
                self.toast = Some((format!("Imported “{title}” into Lead Vault."), false));
                if !self.demo_mode {
                    self.refresh_live(cx);
                } else {
                    cx.invalidate();
                }
            }
            Msg::SelectVaultItem(id) => {
                self.selected_vault_item = Some(id);
                cx.invalidate();
            }
            Msg::SelectVaultGrant(id) => {
                self.selected_vault_grant = Some(id);
                cx.invalidate();
            }
            Msg::RemoveSelectedVaultItem => {
                let Some(item_id) = self.selected_vault_item.clone() else { return };
                if let Some(it) = self.vault.items.iter().find(|i| i.item_id == item_id).cloned() {
                    self.pending_confirm = Some(ConfirmAction::RemoveVaultItem { item_id: it.item_id, title: it.title, grant_count: it.active_grants });
                    cx.invalidate();
                }
            }
            Msg::RevokeSelectedVaultGrant => {
                let Some(grant_id) = self.selected_vault_grant.clone() else { return };
                if let Some(g) = self.vault.grants.iter().find(|g| g.grant_id == grant_id).cloned() {
                    self.pending_confirm = Some(ConfirmAction::RevokeVaultGrant { grant_id: g.grant_id, item_title: g.item_title, grantee: g.grantee_handle });
                    cx.invalidate();
                }
            }
            Msg::SelectShareGrantee(i) => {
                self.share_grantee_idx = i;
                cx.invalidate();
            }
            Msg::SelectShareTtl(i) => {
                self.share_ttl_idx = i;
                cx.invalidate();
            }
            Msg::SelectFillVaultItem(i) => {
                self.fill_vault_item_idx = i;
                self.fill_vault_field_idx = 0;
                cx.invalidate();
            }
            Msg::SelectFillVaultField(i) => {
                self.fill_vault_field_idx = i;
                cx.invalidate();
            }
            Msg::Connected(res) => {
                self.connecting = false;
                match res {
                    Ok(payload) => {
                        self.connected_host_id = Some(payload.host_id);
                        self.status = Some(payload.status);
                        self.profile = Some(payload.profile);
                        let messenger = cx.messenger();
                        payload.conn.spawn_push_listener(move |push| {
                            messenger.send(Msg::Push(push));
                        });
                        self.conn = Some(payload.conn);
                        self.connection_error = None;
                        self.apply_snapshot(payload.snapshot, cx);
                    }
                    Err(e) => {
                        self.connection_error = Some(e);
                        cx.invalidate();
                    }
                }
            }
            Msg::Refreshed(res) => match res {
                Ok(snap) => self.apply_snapshot(snap, cx),
                Err(e) => {
                    self.toast = Some((e, true));
                    cx.invalidate();
                }
            },
            Msg::ActionResult(res) => match res {
                Ok(text) => {
                    if !text.is_empty() {
                        self.toast = Some((text, false));
                    }
                    cx.invalidate();
                }
                Err(e) => {
                    self.toast = Some((e, true));
                    cx.invalidate();
                }
            },
            Msg::Push(push) => match push {
                ServerPush::PtyOutput { handle, bytes, .. } => {
                    if self.selected_agent.as_deref() == Some(handle.as_str()) {
                        self.terminal.update(cx, |t, cx| t.write_vt(&bytes, cx));
                    }
                }
                ServerPush::PtySnapshot { handle, snapshot, .. } => {
                    if self.selected_agent.as_deref() == Some(handle.as_str()) {
                        self.terminal.update(cx, |t, cx| t.load_content(&snapshot, cx));
                    }
                }
                ServerPush::AgentUpdated(view) => {
                    if let Some(existing) = self.agents.iter_mut().find(|a| a.agent_id == view.agent_id) {
                        *existing = view;
                    } else {
                        self.agents.push(view);
                    }
                    cx.invalidate();
                }
                ServerPush::BoardUpdated { tree_id, entries } => {
                    if self.active_tree.as_deref() == Some(tree_id.as_str()) {
                        self.board = entries;
                        cx.invalidate();
                    }
                }
                ServerPush::PresenceUpdated(p) => {
                    self.presence = p;
                    cx.invalidate();
                }
                ServerPush::PoolUpdated(pool) => {
                    self.pool = pool;
                    cx.invalidate();
                }
                ServerPush::ProvidersUpdated(providers) => {
                    self.providers = providers;
                    cx.invalidate();
                }
                ServerPush::ScreensUpdated(screens) => {
                    self.screens = screens;
                    cx.invalidate();
                }
                ServerPush::VaultUpdated(vault) => {
                    if self.active_tree.as_deref() == Some(vault.tree_id.as_str()) {
                        self.vault = vault;
                        cx.invalidate();
                    }
                }
                ServerPush::ScreenFrame { screen_id, png_bytes, .. } => {
                    if let Some(frame) = decode_png_frame(&screen_id, &png_bytes) {
                        self.screen_frame = Some(frame);
                        cx.invalidate();
                    }
                }
                ServerPush::Notification(n) => {
                    self.toast = Some((format!("{}: {}", n.title, n.body), n.urgent));
                    cx.invalidate();
                }
                ServerPush::Event(_) | ServerPush::PtyExited { .. } => {}
            },
            Msg::PtyBytes(bytes) => {
                if self.demo_mode {
                    self.terminal.update(cx, |t, cx| t.write_vt(&bytes, cx));
                } else if let Some(agent) = self.current_agent()
                    && let Some(conn) = self.conn.clone()
                {
                    let (tree_id, handle) = (agent.tree_id, agent.handle);
                    olo_kit::app_kit::pool::run(move || {
                        let _ = conn.call(Request::PtyInput { tree_id, handle, bytes });
                    })
                    .detach();
                }
            }
            Msg::PtyResized(cols, rows) => {
                if !self.demo_mode
                    && let Some(agent) = self.current_agent()
                    && let Some(conn) = self.conn.clone()
                {
                    let (tree_id, handle) = (agent.tree_id, agent.handle);
                    olo_kit::app_kit::pool::run(move || {
                        let _ = conn.call(Request::PtyResize { tree_id, handle, cols, rows, cell_w: 8, cell_h: 16 });
                    })
                    .detach();
                }
            }
            Msg::PromptChanged | Msg::BoardInputChanged => cx.invalidate(),
            Msg::SendPrompt => {
                let text = self.prompt_field.read(cx).text().trim().to_owned();
                if text.is_empty() {
                    return;
                }
                let Some(agent) = self.current_agent() else { return };
                self.prompt_field.update(cx, |f, cx| f.set_text("", cx));
                let user = UserIdentity {
                    handle: self.config.user.handle.clone(),
                    email: self.config.user.email.clone(),
                    display_name: self.config.user.display_name.clone(),
                    auth_level: AuthLevel::ClaimedHandle { handle: self.config.user.handle.clone(), email: self.config.user.email.clone() },
                };
                let envelope = match self.envelope_idx {
                    1 => MessageEnvelope::Peer {
                        sender_agent: self.config.user.handle.clone(),
                        sender_tree: agent.tree_id.clone(),
                        sender_session_id: "operator".into(),
                        msg_id: format!("m-{}", olo_factory_proto::now_ms()),
                        reply_to: None,
                    },
                    2 => MessageEnvelope::Relayed {
                        original_person: self.config.user.handle.clone(),
                        via_agent: agent.handle.clone(),
                        via_session_id: agent.lineage.conversation_id.clone().unwrap_or_default(),
                    },
                    _ => MessageEnvelope::Human { user },
                };
                if self.demo_mode {
                    let tag = match self.envelope_idx {
                        1 => "peer",
                        2 => "relayed",
                        _ => "human",
                    };
                    let line = format!("\r\n\x1b[32m❯ [{tag}]\x1b[0m {text}\r\n");
                    self.terminal.update(cx, |t, cx| t.write_vt(line.as_bytes(), cx));
                    self.toast = Some((format!("Delivered to {}.", agent.handle), false));
                    cx.invalidate();
                } else {
                    let selector = TargetSelector { tree_id: agent.tree_id, handles: vec![agent.handle], ..Default::default() };
                    self.run_daemon_action(Request::Send { selector, text, envelope, pin: self.pin_message }, "Message delivered.", cx);
                }
            }
            Msg::SelectEnvelope(i) => {
                self.envelope_idx = i.min(2);
                cx.invalidate();
            }
            Msg::TogglePin(on) => {
                self.pin_message = on;
                cx.invalidate();
            }
            Msg::ApproveChoice(approval_id, choice_index, allow_mode_change) => {
                let Some(agent) = self.current_agent() else { return };
                if self.demo_mode {
                    if let Some(a) = self.agents.iter_mut().find(|a| a.handle == agent.handle) {
                        a.state = AgentState::Working;
                    }
                    self.toast = Some((format!("Approved choice #{choice_index} on {}.", agent.handle), false));
                    cx.invalidate();
                } else {
                    self.run_daemon_action(Request::Approve { tree_id: agent.tree_id, handle: agent.handle, approval_id, choice_index, allow_mode_change, reason: None }, "Approval sent.", cx);
                }
            }
            Msg::StartAgent => {
                if let Some(a) = self.current_agent() {
                    self.run_daemon_action(Request::AgentStart { tree_id: a.tree_id, handle: a.handle }, "Agent started.", cx);
                }
            }
            Msg::StopAgent => {
                if let Some(a) = self.current_agent() {
                    self.run_daemon_action(Request::AgentStop { tree_id: a.tree_id, handle: a.handle, tree_subtree: false }, "Agent stopped.", cx);
                }
            }
            Msg::ForkAgent => {
                if let Some(a) = self.current_agent() {
                    self.run_daemon_action(Request::AgentFork { tree_id: a.tree_id, handle: a.handle, new_handle: None }, "Fork created in new read-only pane.", cx);
                }
            }
            Msg::CompactAgent => {
                if let Some(a) = self.current_agent() {
                    self.run_daemon_action(Request::VerbCompact { tree_id: a.tree_id, handle: a.handle }, "Compact sent.", cx);
                }
            }
            Msg::AdoptFork => {
                if let Some(a) = self.current_agent() {
                    if self.demo_mode {
                        if let Some(ag) = self.agents.iter_mut().find(|x| x.handle == a.handle) {
                            ag.lineage.read_only_fork = false;
                        }
                        self.sync_terminal_for_selected(cx);
                        self.toast = Some((format!("Adopted tree ownership onto {}.", a.handle), false));
                        cx.invalidate();
                    } else {
                        self.run_daemon_action(Request::TreeAdopt { tree_id: a.tree_id, new_owner_handle: a.handle, from_fork: true }, "Tree adopted from fork.", cx);
                    }
                }
            }
            Msg::SetEffort(effort) => {
                if let Some(a) = self.current_agent() {
                    self.run_daemon_action(Request::VerbSetEffort { tree_id: a.tree_id, handle: a.handle, effort }, "Effort updated.", cx);
                }
            }
            Msg::SelectBoardSection(i) => {
                self.board_section_idx = i.min(3);
                cx.invalidate();
            }
            Msg::SelectBoardEntry(entry_id) => {
                self.selected_board_entry = Some(entry_id);
                cx.invalidate();
            }
            Msg::CompleteSelectedBoardEntry => {
                if let Some(entry_id) = self.selected_board_entry.clone() {
                    self.message(Msg::RemoveBoardEntry(entry_id), cx);
                }
            }
            Msg::AddBoardEntry => {
                let text = self.board_field.read(cx).text().trim().to_owned();
                if text.is_empty() {
                    return;
                }
                self.board_field.update(cx, |f, cx| f.set_text("", cx));
                let section = match self.board_section_idx {
                    0 => BoardSection::DecisionsForOwner,
                    1 => BoardSection::BlockedOn,
                    2 => BoardSection::Doing,
                    _ => BoardSection::Next,
                };
                if self.demo_mode {
                    let id = format!("b-{}", olo_factory_proto::now_ms());
                    self.board.push(BoardEntry {
                        id: id.clone(),
                        tree_id: self.active_tree.clone().unwrap_or_default(),
                        section,
                        text,
                        owner: Some(self.config.user.handle.clone()),
                        updated_by: self.config.user.handle.clone(),
                        updated_at: olo_factory_proto::now_ms(),
                    });
                    self.selected_board_entry = Some(id);
                    cx.invalidate();
                } else if let Some(tid) = self.active_tree.clone() {
                    self.run_daemon_action(Request::BoardAdd { tree_id: tid, section, text, owner: Some(self.config.user.handle.clone()) }, "Board updated.", cx);
                }
            }
            Msg::RemoveBoardEntry(entry_id) => {
                if self.demo_mode {
                    self.board.retain(|e| e.id != entry_id);
                    if self.selected_board_entry.as_deref() == Some(entry_id.as_str()) {
                        self.selected_board_entry = self.board.first().map(|e| e.id.clone());
                    }
                    cx.invalidate();
                } else if let Some(tid) = self.active_tree.clone() {
                    self.run_daemon_action(Request::BoardRemove { tree_id: tid, entry_id }, "Board item completed.", cx);
                }
            }
            Msg::SelectPoolRow => cx.invalidate(),
            Msg::TogglePoolAccount => {
                let ordered = self.ordered_pool_indices();
                let Some(row) = self.pool_list.state().single() else { return };
                let Some(&idx) = ordered.get(row) else { return };
                let Some(acc) = self.pool.accounts.get(idx).cloned() else { return };
                let new_state = !acc.enabled;
                if self.demo_mode {
                    self.pool.accounts[idx].enabled = new_state;
                    cx.invalidate();
                } else {
                    self.run_daemon_action(Request::PoolAccountSetEnabled { account_id: acc.id, enabled: new_state }, "Pool account updated.", cx);
                }
            }
            Msg::RemovePoolAccount => {
                let ordered = self.ordered_pool_indices();
                let Some(row) = self.pool_list.state().single() else { return };
                let Some(&idx) = ordered.get(row) else { return };
                let Some(acc) = self.pool.accounts.get(idx).cloned() else { return };
                self.pending_confirm = Some(ConfirmAction::RemovePoolAccount { account_id: acc.id, label: acc.label });
                cx.invalidate();
            }
            Msg::SelectScreenRow => {
                self.load_selected_screen_frame(cx);
                cx.invalidate();
            }
            Msg::ScreenFrameLoaded(sid, png) => {
                if let Some(frame) = decode_png_frame(&sid, &png) {
                    self.screen_frame = Some(frame);
                }
                cx.invalidate();
            }
            Msg::ScreenClick(x, y) => {
                let Some(scr) = self.current_screen() else { return };
                if self.demo_mode {
                    self.toast = Some((format!("Clicked ({x:.0}, {y:.0}) on remote screen {}.", scr.screen_id), false));
                    cx.invalidate();
                } else if let Some(conn) = self.conn.clone() {
                    let sid = scr.screen_id;
                    olo_kit::app_kit::pool::run(move || {
                        let _ = conn.call(Request::ScreenInput { screen_id: sid.clone(), event: ScreenInputEvent::PointerButton { x, y, button: 1, pressed: true } });
                        let _ = conn.call(Request::ScreenInput { screen_id: sid, event: ScreenInputEvent::PointerButton { x, y, button: 1, pressed: false } });
                    })
                    .detach();
                }
            }
            Msg::RefreshScreen => self.load_selected_screen_frame(cx),
            Msg::StopSelectedScreen => {
                let Some(scr) = self.current_screen() else { return };
                self.pending_confirm = Some(ConfirmAction::StopScreen { screen_id: scr.screen_id, name: scr.name });
                cx.invalidate();
            }
            Msg::OpenSheet(sheet) => {
                self.sheet = sheet;
                self.sheet_field_a.update(cx, |f, cx| {
                    f.set_text(
                        match sheet {
                            InlineSheet::PasteSecret => "op://Team/Staging Login/password",
                            InlineSheet::AddPoolAccount => "anthropic",
                            InlineSheet::NewScreen => "QA Desktop",
                            InlineSheet::ShareVaultItem => "",
                            InlineSheet::FillScreenVault | InlineSheet::None => "",
                        },
                        cx,
                    );
                });
                self.sheet_field_b.update(cx, |f, cx| f.set_text("", cx));
                if !matches!(sheet, InlineSheet::FillScreenVault) {
                    self.sheet_field_a.focus(cx);
                }
                cx.invalidate();
            }
            Msg::CloseSheet => {
                self.sheet = InlineSheet::None;
                cx.invalidate();
            }
            Msg::SubmitSheet => {
                let a = self.sheet_field_a.read(cx).text().trim().to_owned();
                let b = self.sheet_field_b.read(cx).text().trim().to_owned();
                let sheet = self.sheet;
                self.sheet = InlineSheet::None;
                match sheet {
                    InlineSheet::PasteSecret => {
                        if let Some(scr) = self.current_screen()
                            && !a.is_empty()
                        {
                            let tree_id = self.active_tree.clone().unwrap_or_else(|| "default".into());
                            let handle = self.selected_agent.clone().unwrap_or_else(|| self.config.user.handle.clone());
                            let secret_value = if self.demo_mode { None } else { olo_factory_proto::op_cli::read_secret(&a).ok() };
                            self.run_daemon_action(
                                Request::ScreenPasteSecret { tree_id, handle, screen_id: scr.screen_id, op_ref: a, secret_value },
                                "Secret typed directly into remote screen (zero agent visibility).",
                                cx,
                            );
                        }
                    }
                    InlineSheet::AddPoolAccount => {
                        if !a.is_empty() {
                            let label = if b.is_empty() { format!("{a} account") } else { b.clone() };
                            let email = b.contains('@').then_some(b);
                            let account = PoolAccountInfo {
                                id: format!("acc-{}", olo_factory_proto::now_ms()),
                                provider: a,
                                label,
                                email,
                                enabled: true,
                                priority: (self.pool.accounts.len() + 1) as i32,
                                status: "healthy".into(),
                                quota_remaining_pct: Some(100.0),
                                reset_at: None,
                                requests_hour: 0,
                                tokens_today: 0,
                                errors_hour: 0,
                                last_error: None,
                            };
                            if self.demo_mode {
                                self.pool.accounts.push(account);
                                cx.invalidate();
                            } else {
                                self.run_daemon_action(Request::PoolAccountUpsert { account, credential: None }, "Pool account added.", cx);
                            }
                        }
                    }
                    InlineSheet::NewScreen => {
                        let name = if a.is_empty() { "Agent Screen".into() } else { a };
                        let assign = (!b.is_empty()).then_some(b);
                        if self.demo_mode {
                            self.screens.push(RemoteScreenInfo {
                                screen_id: format!("scr-{}", self.screens.len() + 1),
                                name,
                                width: 1280,
                                height: 800,
                                scale_pct: 100,
                                running: true,
                                assigned_agent: assign,
                                active_app: Some("Ready".into()),
                                pid: Some(42000),
                                created_at: olo_factory_proto::now_ms(),
                            });
                            cx.invalidate();
                        } else {
                            self.run_daemon_action(Request::ScreenCreate { name, width: 1280, height: 800, assign_agent: assign, initial_command: None }, "Remote screen started.", cx);
                        }
                    }
                    InlineSheet::ShareVaultItem => {
                        let Some(item_id) = self.selected_vault_item.clone() else { return };
                        let grantees = self.subagent_handles();
                        let Some(grantee) = grantees.get(self.share_grantee_idx).or_else(|| grantees.first()).cloned() else { return };
                        let ttl_secs: Option<u64> = match self.share_ttl_idx {
                            0 => Some(15 * 60),
                            1 => Some(30 * 60),
                            2 => Some(60 * 60),
                            3 => Some(4 * 60 * 60),
                            _ => None,
                        };
                        let allowed_fields: Vec<String> = a.split(',').map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()).collect();
                        let note = (!b.is_empty()).then_some(b);
                        if self.demo_mode {
                            let now = olo_factory_proto::now_ms();
                            let title = self.vault.items.iter().find(|i| i.item_id == item_id).map(|i| i.title.clone()).unwrap_or_default();
                            let synced_screens: Vec<String> = self.screens.iter().filter(|s| s.assigned_agent.as_deref() == Some(grantee.as_str())).map(|s| s.screen_id.clone()).collect();
                            self.vault.grants.insert(
                                0,
                                VaultGrantInfo {
                                    grant_id: format!("gr-{}", self.vault.grants.len() + 10),
                                    tree_id: self.active_tree.clone().unwrap_or_else(|| "shiftup-v2".into()),
                                    item_id: item_id.clone(),
                                    item_title: title.clone(),
                                    grantee_handle: grantee.clone(),
                                    granted_by: self.vault.owner_handle.clone(),
                                    allowed_fields,
                                    granted_at: now,
                                    expires_at: ttl_secs.map(|s| now + (s as i64) * 1000),
                                    note,
                                    synced_screens,
                                },
                            );
                            if let Some(it) = self.vault.items.iter_mut().find(|i| i.item_id == item_id) {
                                it.active_grants = self.vault.grants.iter().filter(|g| g.item_id == item_id).count();
                            }
                            self.toast = Some((format!("Shared “{title}” temporarily with {grantee}'s vault."), false));
                            cx.invalidate();
                        } else if let Some(tid) = self.active_tree.clone() {
                            self.run_daemon_action(
                                Request::VaultGrant { tree_id: tid, item_id, grantee_handle: grantee, ttl_secs, allowed_fields, note },
                                "Temporary share granted to subagent vault & synced screens.",
                                cx,
                            );
                        }
                    }
                    InlineSheet::FillScreenVault => {
                        if let Some(scr) = self.current_screen() {
                            let items = self.vault_items_for_screen(&scr);
                            if let Some(item) = items.get(self.fill_vault_item_idx).or_else(|| items.first()) {
                                let field = item.field_keys.get(self.fill_vault_field_idx).cloned().unwrap_or_else(|| "password".into());
                                if self.demo_mode {
                                    self.toast = Some((format!("Filled {field} from “{}” directly into {} (zero transcript leak).", item.title, scr.name), false));
                                    cx.invalidate();
                                } else {
                                    self.run_daemon_action(
                                        Request::ScreenVaultFill { screen_id: scr.screen_id, item_id: item.item_id.clone(), field },
                                        "Credential filled into remote screen (zero transcript leak).",
                                        cx,
                                    );
                                }
                            }
                        }
                    }
                    InlineSheet::None => {}
                }
            }
            Msg::CancelConfirm => {
                self.pending_confirm = None;
                cx.invalidate();
            }
            Msg::ExecuteConfirm => {
                let Some(action) = self.pending_confirm.take() else { return };
                match action {
                    ConfirmAction::RemoveVaultItem { item_id, .. } => {
                        if self.demo_mode {
                            self.vault.items.retain(|i| i.item_id != item_id);
                            self.vault.grants.retain(|g| g.item_id != item_id);
                            self.selected_vault_item = self.vault.items.first().map(|i| i.item_id.clone());
                            self.selected_vault_grant = self.vault.grants.first().map(|g| g.grant_id.clone());
                            self.toast = Some(("Removed vault item and revoked all subagent/screen shares.".into(), false));
                            cx.invalidate();
                        } else if let Some(tid) = self.active_tree.clone() {
                            self.run_daemon_action(Request::VaultRemove { tree_id: tid, item_id }, "Vault item removed.", cx);
                        }
                    }
                    ConfirmAction::RevokeVaultGrant { grant_id, .. } => {
                        if self.demo_mode {
                            if let Some(pos) = self.vault.grants.iter().position(|g| g.grant_id == grant_id) {
                                let removed = self.vault.grants.remove(pos);
                                if let Some(it) = self.vault.items.iter_mut().find(|i| i.item_id == removed.item_id) {
                                    it.active_grants = self.vault.grants.iter().filter(|g| g.item_id == removed.item_id).count();
                                }
                                self.selected_vault_grant = self.vault.grants.first().map(|g| g.grant_id.clone());
                                self.toast = Some((format!("Revoked {}'s access to “{}” (screens updated).", removed.grantee_handle, removed.item_title), false));
                            }
                            cx.invalidate();
                        } else if let Some(tid) = self.active_tree.clone() {
                            self.run_daemon_action(Request::VaultRevoke { tree_id: tid, grant_id }, "Subagent share revoked.", cx);
                        }
                    }
                    ConfirmAction::RemovePoolAccount { account_id, .. } => {
                        if self.demo_mode {
                            self.pool.accounts.retain(|a| a.id != account_id);
                            self.pool.total_requests_hour = self.pool.accounts.iter().map(|a| a.requests_hour).sum();
                            self.pool.total_tokens_today = self.pool.accounts.iter().map(|a| a.tokens_today).sum();
                            cx.invalidate();
                        } else {
                            self.run_daemon_action(Request::PoolAccountRemove { account_id }, "Pool account removed.", cx);
                        }
                    }
                    ConfirmAction::StopScreen { screen_id, .. } => {
                        if self.demo_mode {
                            if let Some(s) = self.screens.iter_mut().find(|x| x.screen_id == screen_id) {
                                s.running = false;
                            }
                            cx.invalidate();
                        } else {
                            self.run_daemon_action(Request::ScreenStop { screen_id }, "Remote screen stopped.", cx);
                        }
                    }
                }
            }
            Msg::RetryConnect => {
                if let Some(hid) = self.config.active_host_id.clone().or_else(|| self.config.hosts.first().map(|h| h.id.clone())) {
                    self.connect_host(&hid, cx);
                }
            }
            Msg::ToggleStandaloneTheme(mode) => {
                if self.standalone {
                    theme::set_standalone_mode(mode);
                    self.config.standalone_theme = Some(if mode == ThemeMode::Dark { "dark".into() } else { "light".into() });
                    let _ = save_config(&self.config);
                    cx.invalidate();
                }
            }
        }
    }

    fn body(&mut self, cx: &mut Cx<Self>) -> Element {
        let win_w = f32::from(cx.viewport_size().width).max(MIN_WIDTH);
        let win_h = f32::from(cx.viewport_size().height).max(MIN_HEIGHT);
        let menu_bar = MenuBar::of(self, cx, Self::menus);

        // Tabs mark ONLY what needs the person: small amber counts on Agent and Providers;
        // Providers badge counts BOTH warning providers and warning/error pool accounts so it matches what's shown!
        let agent_attention_cnt = self.agents.iter().filter(|a| a.state.needs_attention()).count();
        let prov_warn_cnt = self
            .providers
            .iter()
            .filter(|prov| {
                let retrying = self.agents.iter().any(|a| a.cli == prov.cli && matches!(a.state, AgentState::ProviderCapacity { .. } | AgentState::QuotaExhausted { .. }));
                retrying || (!prov.use_token_pool && !prov.direct_signed_in)
            })
            .count();
        let pool_acc_warn_cnt = self
            .pool
            .accounts
            .iter()
            .filter(|a| a.enabled && (a.status.eq_ignore_ascii_case("error") || a.status.eq_ignore_ascii_case("warning") || a.quota_remaining_pct.is_some_and(|q| q <= 25.0)))
            .count();
        let providers_badge_cnt = prov_warn_cnt + pool_acc_warn_cnt;
        let tab_badges = vec![
            (agent_attention_cnt > 0).then(|| (SharedString::from(agent_attention_cnt.to_string()), AMBER_WARN)),
            None,
            None,
            (providers_badge_cnt > 0).then(|| (SharedString::from(providers_badge_cnt.to_string()), AMBER_WARN)),
            None,
        ];

        let panes = self.side_pane.panes(win_w, REST_MIN);
        let rest_w = match panes {
            Panes::Both(sw) => (win_w - sw - 2.0 * m::WINDOW_INSET - 8.0).max(260.0),
            _ => (win_w - 2.0 * m::WINDOW_INSET - 8.0).max(260.0),
        };

        let show_status_bar = win_h >= 270.0;
        let tight_v = win_h < 270.0;
        let chrome_h = 24.0 + if show_status_bar { 22.0 } else { 0.0 } + if tight_v { 8.0 } else { 16.0 } + 46.0;
        let tab_h = (win_h - chrome_h).max(120.0);
        let active_page = if self.is_disconnected() {
            self.build_disconnected_alert(cx)
        } else {
            match self.tab {
                MainTab::Agent => self.build_agent_tab(cx, rest_w, tab_h),
                MainTab::Board => self.build_board_tab(cx, rest_w, tab_h),
                MainTab::Vault => self.build_vault_tab(cx, rest_w, tab_h),
                MainTab::TokenPool => self.build_pool_tab(cx, rest_w, tab_h),
                MainTab::Screens => self.build_screens_tab(cx, rest_w, tab_h),
            }
        };

        let tab_labels = if rest_w >= 580.0 {
            vec![SharedString::from("Agent"), SharedString::from("Status Board"), SharedString::from("Vault"), SharedString::from("Providers"), SharedString::from("Agent Screens")]
        } else {
            vec![SharedString::from("Agent"), SharedString::from("Board"), SharedString::from("Vault"), SharedString::from("Providers"), SharedString::from("Screens")]
        };

        let mut tabs = TabView::new("factory-tabs", tab_labels, self.tab.index()).on_select(cx.msg_with(|i: &usize| Msg::SelectTab(*i))).child(active_page);
        if rest_w >= 435.0 {
            tabs = tabs.badges(tab_badges);
        }

        let right_workspace = div().flex_1().min_w_0().h_full().px(px(m::SPACING)).py(px(if tight_v { 4.0 } else { m::SPACING })).child(tabs);

        let main_row: Element = match panes {
            Panes::Both(sw) => {
                let sidebar = div().w(px(sw)).flex_shrink_0().h_full().child(self.build_sidebar(cx, sw, tight_v));
                let divider = side_divider_within(&self.side_pane, sw, "Agent Tree Sidebar", cx.msg(Msg::PaneMoved));
                div().relative().flex_1().min_h_0().w_full().flex().flex_row().child(sidebar).child(right_workspace).child(divider).into_element()
            }
            Panes::Pane => div().flex_1().min_h_0().w_full().child(self.build_sidebar(cx, win_w, tight_v)).into_element(),
            Panes::Rest => div().flex_1().min_h_0().w_full().flex().flex_row().child(right_workspace).into_element(),
        };

        // Full-width compact BeOS status strip (22pt); omitted on ultra-short horizontal thirds (<270pt)
        // so 1280×800 horizontal-third tiles keep full readable terminal rows even with alerts open.
        let status_bar = show_status_bar.then(|| self.build_bottom_status_bar(win_w));

        let mut root = div().relative().flex().flex_col().size_full();
        if self.standalone_csd {
            root = root.child(build_standalone_csd_bar_titled("Olo Agent Factory", cx));
        }
        root = root.child(menu_bar).child(main_row).children(status_bar);
        if self.standalone_csd {
            root = root.child(
                canvas(|g, b| {
                    let p = theme::palette();
                    let border = style::c(olo_theme::mix(p.panel_background, p.panel_text, 0.24));
                    style::frame_rect(g, style::snap(g, b), border);
                })
                .paint_key(style::key("standalone-csd-frame"))
                .absolute()
                .inset_0(),
            );
        }
        root.into_element()
    }
}

impl FactoryApp {
    fn build_disconnected_alert(&self, cx: &mut Cx<Self>) -> Element {
        let p = theme::palette();
        let host_label = self.config.active_host_id.as_deref().and_then(|id| self.config.hosts.iter().find(|h| h.id == id)).map(|h| h.label.clone()).unwrap_or_else(|| "olo-factoryd".into());
        let title = if host_label.eq_ignore_ascii_case("This Computer") || host_label.eq_ignore_ascii_case("This Host (local)") {
            "Can’t Reach This Computer".to_owned()
        } else {
            format!("Can’t Reach {host_label}")
        };

        let mut body_els: Vec<Element> = vec![
            StringView::new("Olo Agent Factory couldn’t connect to the host daemon. Click Set Up Host… to launch the guided setup wizard, or open Manage Hosts… to connect to another machine.")
                .small(true)
                .dim(true)
                .wrap(true)
                .into_element(),
        ];
        if let Some(err) = &self.connection_error {
            body_els.push(StringView::new(err.clone()).mono(true).small(true).dim(true).wrap(true).into_element());
        }

        let active_is_local = self.config.active_host_id.as_deref().and_then(|id| self.config.hosts.iter().find(|h| h.id == id)).is_some_and(HostEntry::is_local);
        let actions = div().w_full().flex().flex_row().items_center().justify_between().child(Button::new("Manage Hosts…").on_click(cx.msg(Msg::OpenManageHosts))).child(
            button_row().child(Button::new("Try Again").on_click(cx.msg(Msg::RetryConnect))).child(Button::new("Set Up Host…").default(true).on_click(cx.msg(Msg::OpenSetupWizard(active_is_local)))),
        );

        let alert = beos_alert_card("disconnected-alert", "stop", p.failure, title, body_els, actions);

        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .px(px(m::SECTION))
            .child(div().flex_1())
            .child(div().w_full().max_w(px(520.0)).flex_shrink_0().child(alert))
            .child(div().flex_1())
            .child(div().flex_1())
            .into_element()
    }

    fn build_confirm_alert_for_tab(&self, tab: MainTab, cx: &mut Cx<Self>) -> Option<Element> {
        let action = self.pending_confirm.as_ref()?;
        let (title, detail, confirm_label) = match (tab, action) {
            (MainTab::Vault, ConfirmAction::RemoveVaultItem { title, grant_count, .. }) => {
                let extra = match *grant_count {
                    0 => "This item will be permanently removed from the Lead Vault.".to_owned(),
                    1 => "This will also revoke 1 active subagent share and remove it from synced Agent Screens.".to_owned(),
                    n => format!("This will also revoke {n} active subagent shares and remove it from synced Agent Screens."),
                };
                (format!("Remove “{title}”?"), extra, "Remove Item")
            }
            (MainTab::Vault, ConfirmAction::RevokeVaultGrant { item_title, grantee, .. }) => {
                (format!("Revoke {grantee}’s access to “{item_title}”?"), "The credential will be removed immediately from that subagent’s synced Agent Screens.".to_owned(), "Revoke Share")
            }
            (MainTab::TokenPool, ConfirmAction::RemovePoolAccount { label, .. }) => {
                (format!("Remove “{label}” from Token Pool?"), "Agents using this pool will route future turns through the remaining active accounts.".to_owned(), "Remove Account")
            }
            (MainTab::Screens, ConfirmAction::StopScreen { name, .. }) => {
                (format!("Stop remote screen “{name}”?"), "Running browser windows and apps inside this headless screen will be terminated.".to_owned(), "Stop Screen")
            }
            _ => return None,
        };

        let actions = button_row().child(Button::new("Cancel").on_click(cx.msg(Msg::CancelConfirm))).child(Button::new(confirm_label).default(true).on_click(cx.msg(Msg::ExecuteConfirm)));

        Some(beos_alert_card("inline-confirm-alert", "warning", AMBER_WARN, title, vec![StringView::new(detail).small(true).dim(true).wrap(true).into_element()], actions))
    }

    fn build_bottom_status_bar(&self, win_w: f32) -> Element {
        let p = theme::palette();
        let left_text = if self.is_disconnected() {
            "Not connected".into()
        } else if let Some(st) = &self.status {
            format!("{} · {} live · v{}", st.user, st.live_agents, st.version)
        } else if self.connecting {
            "Connecting to olo-factoryd…".into()
        } else {
            "Local or SSH+QUIC via op://".into()
        };
        let left_color = style::secondary_text(&p);

        let (right_text, right_color) = if let Some((text, is_err)) = &self.toast {
            let ink = if *is_err { style::c(olo_theme::readable(p.failure, p.panel_background, 4.5)) } else { style::secondary_text(&p) };
            (text.clone(), ink)
        } else {
            let others = self.presence.len().saturating_sub(1);
            let txt = match others {
                0 => String::new(),
                1 => "1 other client online".to_owned(),
                n => format!("{n} other clients online"),
            };
            (txt, style::secondary_text(&p))
        };

        let bg = canvas(|g, b| {
            let p = theme::palette();
            style::fill_rect(g, b, style::c(p.panel_background));
            let line = style::c(olo_theme::mix(p.panel_background, p.panel_text, 0.14));
            style::hline(g, b.left(), b.right(), b.top(), line);
        })
        .paint_key(style::key("factory-status-bar"))
        .absolute()
        .inset_0();

        let mut row = div()
            .relative()
            .w_full()
            .px(px(m::WINDOW_INSET))
            .py(px(3.0))
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(m::SPACING))
            .flex_shrink_0()
            .child(bg)
            .child(div().flex_1().min_w_0().child(StringView::new(left_text).small(true).color(left_color).cut_words(true).height(16.0)));
        if !right_text.is_empty() && win_w >= 480.0 {
            row = row.child(div().flex_shrink_0().child(StringView::new(right_text).small(true).color(right_color).height(16.0)));
        }
        row.into_element()
    }
}

/// Sleek 32pt standalone CSD titlebar rendered ONLY on CSD-only Linux Wayland
/// desktops (GNOME / Mutter) where no compositor window decoration exists.
fn build_standalone_csd_bar_titled<V: View>(title: &str, cx: &mut Cx<V>) -> Element {
    let title_str = title.to_owned();
    let bg = canvas(|g, b| {
        let p = theme::palette();
        let bar_bg =
            if p.mode == ThemeMode::Dark { style::c(olo_theme::mix(p.panel_background, olo_theme::BLACK, 0.22)) } else { style::c(olo_theme::mix(p.panel_background, olo_theme::BLACK, 0.06)) };
        style::fill_rect(g, b, bar_bg);
        let sep = style::c(olo_theme::mix(p.panel_background, p.panel_text, 0.16));
        style::hline_above(g, b.left(), b.right(), b.bottom(), sep);
    })
    .paint_key(style::key("standalone-csd-bar"))
    .absolute()
    .inset_0();

    let app_icon = canvas(|g, b| {
        icons::paint(g, b, "agent-factory");
    })
    .paint_key(style::key("csd-app-icon"))
    .w(px(16.0))
    .h(px(16.0))
    .flex_shrink_0();

    let drag_region = div()
        .flex_1()
        .min_w_0()
        .h_full()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .on_mouse_down(MouseButton::Left, |_, wcx| {
            wcx.start_window_move();
        })
        .child(app_icon)
        .child(StringView::new(title_str).bold(true).height(28.0));

    let close_btn = Button::new("×").id("csd-close-btn").small().tip("Close Window").on_click(cx.listener(|_, _, wcx| wcx.close_window()));

    div().relative().w_full().h(px(32.0)).px(px(10.0)).flex().flex_row().items_center().justify_between().gap(px(8.0)).flex_shrink_0().child(bg).child(drag_region).child(close_btn).into_element()
}

pub(crate) fn is_standalone_csd_env() -> bool {
    let standalone = std::env::args().skip(1).any(|a| a == "--standalone") || std::env::var_os("OLO_SOCKET").is_none_or(|v| v.is_empty());
    needs_standalone_csd(standalone)
}

pub(crate) fn dialog_csd_wrap<V: View>(title: &str, border_key: &'static str, body: Element, cx: &mut Cx<V>) -> Element {
    let csd = is_standalone_csd_env();
    let mut root = div().relative().size_full().flex().flex_col();
    if csd {
        root = root.child(build_standalone_csd_bar_titled(title, cx));
    }
    root = root.child(body).child(
        canvas(move |g, b| {
            let p = theme::palette();
            if csd || p.mode == ThemeMode::Dark {
                let border =
                    if p.mode == ThemeMode::Dark { style::c(olo_theme::mix(p.panel_background, olo_theme::WHITE, 0.24)) } else { style::c(olo_theme::mix(p.panel_background, p.panel_text, 0.24)) };
                style::frame_rect(g, style::snap(g, b), border);
            }
        })
        .paint_key(style::key((border_key, csd)))
        .absolute()
        .inset_0(),
    );
    root.into_element()
}

/// BeOS sunken empty well: preserves the sunken frame even when empty, anchors
/// the 48pt icon + bold title + guidance cleanly at ⅓ well height so paired empty
/// columns align on the exact same horizontal baseline!
fn factory_empty_well(icon: &'static str, title: &str, detail: &str, compact: bool) -> Element {
    let title_s = title.to_owned();
    let detail_s = detail.to_owned();

    let bg = canvas(|g, b| {
        let p = theme::palette();
        let inner = style::inset(g, b, 2.0);
        style::fill_rect(g, inner, style::c(style::card_paper(&p).0));
        style::sunken(g, b, &p, false);
    })
    .paint_key(style::key(("empty-well-bg", icon)))
    .absolute()
    .inset_0();

    let mut content = div().w_full().max_w(px(300.0)).flex().flex_col().items_center().gap(px(m::TIGHT)).flex_shrink_0();
    if !compact {
        content = content.child(
            canvas(move |g, b| {
                icons::paint(g, b, icon);
            })
            .paint_key(style::key(("empty-well-icon", icon)))
            .w(px(48.0))
            .h(px(48.0))
            .mb(px(4.0)),
        );
    }
    content = content
        .child(div().w_full().text_center().font_weight(FontWeight::BOLD).child(title_s))
        .child(div().w_full().min_h(px(48.0)).text_center().text_size(px(style::DETAIL_SIZE)).text_color(style::secondary_text(&theme::palette())).child(detail_s));

    div()
        .relative()
        .flex_1()
        .min_h_0()
        .w_full()
        .flex()
        .flex_col()
        .items_center()
        .px(px(m::SECTION))
        .child(bg)
        .child(div().flex_1())
        .child(content)
        .child(div().flex_1())
        .child(div().flex_1())
        .into_element()
}

fn needs_standalone_csd(standalone: bool) -> bool {
    if !standalone || !cfg!(target_os = "linux") {
        return false;
    }
    if std::env::var("OLO_FACTORY_CSD").ok().as_deref() == Some("1") {
        return true;
    }
    if std::env::var("OLO_FACTORY_CSD").ok().as_deref() == Some("0") {
        return false;
    }
    let desk = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default().to_ascii_lowercase();
    desk.contains("gnome") || desk.contains("ubuntu") || desk.contains("pop") || desk.contains("pantheon") || desk.contains("cosmic")
}

/// High-contrast readable amber ink on any background (`bg`), passing WCAG >=4.5:1
/// in both light mode (rich dark ochre on white) and dark mode (warm gold on dark/blue).
fn warning_ink_on(bg: Rgba, p: &olo_theme::Palette) -> Hsla {
    let base = if p.mode == ThemeMode::Light { [0x9A, 0x5B, 0x00, 0xFF] } else { AMBER_WARN };
    style::c(olo_theme::readable(base, bg, 4.5))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum StatusMark {
    Healthy,
    Busy,
    Warning,
    Error,
    Off,
}

fn state_mark(state: &AgentState) -> StatusMark {
    match state {
        AgentState::Working | AgentState::Idle => StatusMark::Healthy,
        AgentState::Starting | AgentState::Draining { .. } => StatusMark::Busy,
        AgentState::Paused { .. }
        | AgentState::WaitingApproval(_)
        | AgentState::WaitingQuestion(_)
        | AgentState::QueuedQuestion(_)
        | AgentState::SlowResponseMenu { .. }
        | AgentState::ProviderCapacity { .. }
        | AgentState::QuotaExhausted { .. }
        | AgentState::ContentFiltered { .. } => StatusMark::Warning,
        AgentState::AuthExpired { .. } | AgentState::ResumeMismatch { .. } => StatusMark::Error,
        AgentState::Exited { code } if *code != 0 => StatusMark::Error,
        AgentState::Stopped | AgentState::Done | AgentState::Exited { .. } | AgentState::Unknown { .. } => StatusMark::Off,
    }
}

/// Paint semantic status marks: green dot (healthy), neutral ¾-arc spinner (in-progress),
/// solid filled amber triangle (warning — never a hollow circle!), red square (error), grey dot (off).
fn paint_status_mark(g: &mut Painter, center: olo_kit::Point<Pixels>, across: f32, mark: StatusMark, bg: Rgba) {
    match mark {
        StatusMark::Healthy => olo_kit::widgets::paint_light(g, center, across, Light::On),
        StatusMark::Busy => olo_kit::widgets::paint_busy(g, center, across),
        StatusMark::Error => olo_kit::widgets::paint_light(g, center, across, Light::Down),
        StatusMark::Off => olo_kit::widgets::paint_light(g, center, across, Light::Off),
        StatusMark::Warning => {
            let p = theme::palette();
            let color = if p.mode == ThemeMode::Dark { style::c(AMBER_WARN) } else { style::c(olo_theme::readable(AMBER_WARN, bg, 3.0)) };
            let r = across * 0.52;
            let mut pb = PathBuilder::fill();
            pb.move_to(point(center.x, center.y - px(r * 0.95)));
            pb.line_to(point(center.x + px(r), center.y + px(r * 0.85)));
            pb.line_to(point(center.x - px(r), center.y + px(r * 0.85)));
            pb.close();
            if let Ok(path) = pb.build() {
                g.paint_path(path, color);
            }
        }
    }
}

fn status_mark_el(mark: StatusMark, bg: Rgba) -> Element {
    canvas(move |g, b| paint_status_mark(g, b.center(), 8.0, mark, bg)).paint_key(style::key(("status-mark", mark, bg))).w(px(8.0)).h(px(8.0)).flex_shrink_0().into_element()
}

/// Unified pill component across the entire app: single height (`m::LABEL_ROW`),
/// regular weight, secondary ink (monospace ONLY for IDs/harnesses), adapting cleanly on selected rows!
fn factory_pill(text: impl Into<SharedString>, mono: bool, selected: bool) -> Element {
    let text: SharedString = text.into();
    let font = if mono { style::mono_font(FontWeight::NORMAL) } else { style::ui_font(FontWeight::NORMAL) };
    let w = style::pill_width(&text, style::SMALL_SIZE - 0.5, &font);
    let painted = text.clone();
    canvas(move |g, b| {
        let p = theme::palette();
        let (bg, ink) = if selected {
            let sel_ink = style::c(p.list_selected_item_text);
            (sel_ink.opacity(0.18), sel_ink)
        } else {
            (style::c(olo_theme::mix(p.document_background, p.document_text, 0.09)), style::secondary_text(&p))
        };
        let f = if mono { style::mono_font(FontWeight::NORMAL) } else { style::ui_font(FontWeight::NORMAL) };
        style::pill(g, b.left(), b.center().y, &painted, style::SMALL_SIZE - 0.5, f, bg, ink);
    })
    .paint_key(style::key(("fpill", &text, mono, selected)))
    .w(px(w))
    .h(px(m::LABEL_ROW))
    .flex_shrink_0()
    .into_element()
}

/// BeOS alert card construction: neutral lifted panel surface with crisp 1pt accent border
/// (NO doubled thick left bar!), 32pt BeOS icon, bold title, content column, and right-aligned button row.
pub(crate) fn beos_alert_card(key_id: &'static str, icon_name: &'static str, accent: Rgba, title: impl Into<SharedString>, body: Vec<Element>, actions: Element) -> Element {
    beos_alert_card_opt(key_id, icon_name, accent, title, body, Some(actions))
}

pub(crate) fn beos_alert_card_opt(key_id: &'static str, icon_name: &'static str, accent: Rgba, title: impl Into<SharedString>, body: Vec<Element>, actions: Option<Element>) -> Element {
    let icon_el = canvas(move |g, b| {
        icons::paint(g, b, icon_name);
    })
    .paint_key(style::key((key_id, icon_name)))
    .w(px(32.0))
    .h(px(32.0))
    .flex_shrink_0();

    let mut content_col = div().flex_1().min_w_0().flex().flex_col().gap(px(m::TIGHT)).child(StringView::new(title).bold(true).height(m::LABEL_ROW));
    for el in body {
        content_col = content_col.child(el);
    }
    if let Some(act) = actions {
        content_col = content_col.child(div().pt(px(2.0)).w_full().child(act));
    }

    olo_card_inner(key_id, false, None, Some(accent), m::STACK, div().flex().flex_row().items_start().gap(px(m::SPACING)).w_full().child(icon_el).child(content_col))
}

/// Native Olo lifted card surface with uniform left inset (so text NEVER shifts horizontally
/// when a problem stripe is present or absent!).
fn olo_card(key_id: impl Into<SharedString>, left_accent: Option<Rgba>, border_tint: Option<Rgba>, content: impl IntoElement) -> Element {
    olo_card_inner(key_id, false, left_accent, border_tint, m::STACK, content)
}

fn olo_card_compact(key_id: impl Into<SharedString>, left_accent: Option<Rgba>, border_tint: Option<Rgba>, content: impl IntoElement) -> Element {
    olo_card_inner(key_id, false, left_accent, border_tint, 3.0, content)
}

fn olo_card_alert_compact(key_id: impl Into<SharedString>, left_accent: Option<Rgba>, border_tint: Option<Rgba>, content: impl IntoElement) -> Element {
    olo_card_inner(key_id, false, left_accent, border_tint, 8.0, content)
}

fn olo_card_selectable(key_id: impl Into<SharedString>, selected: bool, left_accent: Option<Rgba>, content: impl IntoElement) -> Element {
    olo_card_inner(key_id, selected, left_accent, None, m::STACK, content)
}

fn olo_card_inner(key_id: impl Into<SharedString>, selected: bool, left_accent: Option<Rgba>, border_tint: Option<Rgba>, pad_y: f32, content: impl IntoElement) -> Element {
    let key_id: SharedString = key_id.into();
    // Constant left inset across every card so titles/pills align on one vertical axis regardless of problem bar!
    let pad_left = m::CARD_INSET + 2.0;
    let bg = canvas(move |g, b| {
        let p = theme::palette();
        style::card(g, b, &p, false, selected);
        let r = style::snap(g, b);
        if let Some(bt) = border_tint {
            // In dark mode, lift alert cards gently off the tab well so the card reads as a distinct surface (M9).
            if p.mode == ThemeMode::Dark && !selected {
                let lifted = style::c(olo_theme::mix(p.panel_background, olo_theme::WHITE, 0.06));
                g.paint_quad(fill(r, lifted).corner_radii(px(m::CARD_RADIUS)));
            }
            let c: Hsla = style::c(olo_theme::readable(bt, p.panel_background, 3.0));
            g.paint_quad(fill(r, Hsla::transparent_black()).corner_radii(px(m::CARD_RADIUS)).border_widths(style::hairline(g)).border_color(c));
        }
        if let Some(acc) = left_accent {
            let c: Hsla = style::c(acc);
            let stripe = Bounds::new(point(r.left() + px(1.0), r.top() + px(4.0)), size(px(3.0), (r.size.height - px(8.0)).max(px(0.0))));
            g.paint_quad(fill(stripe, c).corner_radii(px(1.5)));
        }
    })
    .paint_key(style::key((&key_id, selected, left_accent, border_tint)))
    .absolute()
    .inset_0();

    div().relative().w_full().flex_shrink_0().pl(px(pad_left)).pr(px(m::CARD_INSET)).py(px(pad_y)).child(bg).child(content).into_element()
}

fn clean_approval_button_label(ch: &olo_factory_proto::ApprovalChoice, avail_w: f32) -> String {
    if ch.is_reject {
        return "Deny".into();
    }
    if ch.safe_once {
        return "Allow Once".into();
    }
    let raw = ch.label.trim();
    let cleaned = raw
        .strip_prefix("Yes, and don't ask again for ")
        .map(|rest| format!("Always Allow {rest}"))
        .or_else(|| raw.strip_prefix("Yes, and don't ask again").map(|_| "Always Allow".to_owned()))
        .unwrap_or_else(|| raw.to_owned());
    let max_chars = if avail_w >= 560.0 { 32 } else { 26 };
    if cleaned.chars().count() <= max_chars {
        cleaned
    } else {
        let mut out = String::new();
        for w in cleaned.split_whitespace() {
            if out.chars().count() + w.chars().count() + 1 >= max_chars {
                break;
            }
            if !out.is_empty() {
                out.push(' ');
            }
            out.push_str(w);
        }
        if out.is_empty() { "Always Allow".into() } else { format!("{out}…") }
    }
}

fn split_embedded_command(text: &str) -> (String, Option<String>) {
    for marker in [" for jato ", " for cargo ", " for of ", " for git "] {
        if let Some(pos) = text.find(marker) {
            let lead = text[..pos].trim().to_owned();
            let cmd = text[pos + 5..].trim().to_owned();
            return (lead, Some(cmd));
        }
    }
    (text.to_owned(), None)
}

fn short_op_vault_ref(op_ref: &str) -> String {
    if let Some(rest) = op_ref.strip_prefix("op://")
        && let Some((vault, _)) = rest.split_once('/')
    {
        return format!("op://{vault}");
    }
    op_ref.to_owned()
}

fn pool_account_priority(acc: &PoolAccountInfo) -> u8 {
    if !acc.enabled {
        return 3;
    }
    if acc.status.eq_ignore_ascii_case("error") {
        0
    } else if acc.status.eq_ignore_ascii_case("warning") || acc.quota_remaining_pct.is_some_and(|q| q <= 25.0) {
        1
    } else {
        2
    }
}

fn format_elapsed_ms(started_at: Option<i64>, finished_at: Option<i64>, now_ms: i64) -> String {
    let Some(start) = started_at else { return "—".into() };
    let end = finished_at.unwrap_or(now_ms);
    let secs = ((end - start).max(0) / 1000) as u64;
    if secs >= 3600 {
        format!("{}h {}m", secs / 3600, (secs % 3600) / 60)
    } else if secs >= 60 {
        format!("{}m {:02}s", secs / 60, secs % 60)
    } else {
        format!("{secs}s")
    }
}

fn current_hhmm() -> String {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let h = (secs / 3600) % 24;
    let m = (secs / 60) % 60;
    format!("{h:02}:{m:02}")
}

fn fetch_snapshot(conn: &FactoryConn, requested_tree: Option<String>) -> Result<FullSnapshot, String> {
    let trees = match conn.call(Request::TreeList)? {
        ResponseData::Trees(t) => t,
        _ => Vec::new(),
    };
    let active_tree = requested_tree.filter(|id| trees.iter().any(|t| &t.tree_id == id)).or_else(|| trees.first().map(|t| t.tree_id.clone()));

    let agents = match conn.call(Request::AgentList { tree_id: active_tree.clone(), tag: None })? {
        ResponseData::Agents(a) => a,
        _ => Vec::new(),
    };
    let board = if let Some(tid) = active_tree.clone() {
        match conn.call(Request::BoardGet { tree_id: tid }) {
            Ok(ResponseData::Board(b)) => b,
            _ => Vec::new(),
        }
    } else {
        Vec::new()
    };
    let jobs = if let Some(tid) = active_tree.clone() {
        match conn.call(Request::JobList { tree_id: tid }) {
            Ok(ResponseData::Jobs(j)) => j,
            _ => Vec::new(),
        }
    } else {
        Vec::new()
    };
    let slots = match conn.call(Request::SlotList) {
        Ok(ResponseData::Slots(s)) => s,
        _ => Vec::new(),
    };
    let pool = match conn.call(Request::PoolStatus) {
        Ok(ResponseData::PoolStatus(p)) => p,
        _ => PoolStatus::default(),
    };
    let providers = match conn.call(Request::ProviderList) {
        Ok(ResponseData::Providers(p)) => p,
        _ => Vec::new(),
    };
    let agy_auth = match conn.call(Request::AgyAuthStatus) {
        Ok(ResponseData::AgyAuthStatus(a)) => a,
        _ => AgyAuthStatus::default(),
    };
    let vault = if let Some(tid) = active_tree.clone() {
        match conn.call(Request::VaultList { tree_id: tid, agent_handle: None }) {
            Ok(ResponseData::VaultSnapshot(v)) => v,
            _ => VaultSnapshot::default(),
        }
    } else {
        VaultSnapshot::default()
    };
    let screens = match conn.call(Request::ScreenList) {
        Ok(ResponseData::Screens(s)) => s,
        _ => Vec::new(),
    };
    let presence = match conn.call(Request::PresenceList) {
        Ok(ResponseData::Presence(p)) => p,
        _ => Vec::new(),
    };
    Ok(FullSnapshot { trees, agents, board, jobs, slots, pool, providers, agy_auth, vault, screens, presence, active_tree })
}

fn decode_png_frame(screen_id: &str, png_bytes: &[u8]) -> Option<DecodedFrame> {
    if png_bytes.is_empty() {
        return None;
    }
    let dyn_img = image::load_from_memory(png_bytes).ok()?;
    let mut rgba = dyn_img.to_rgba8();
    let (w, h) = (rgba.width(), rgba.height());
    // Interface Kit draws BGRA straight alpha.
    for px in rgba.as_mut().as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }
    let image = Arc::new(RenderImage::new([image::Frame::new(rgba)]));
    Some(DecodedFrame { screen_id: screen_id.to_owned(), width: w, height: h, image })
}

fn agent_priority(state: &AgentState) -> u8 {
    match state {
        AgentState::AuthExpired { .. } | AgentState::ResumeMismatch { .. } => 0,
        AgentState::Exited { code } if *code != 0 => 0,
        AgentState::WaitingApproval(_) | AgentState::WaitingQuestion(_) | AgentState::SlowResponseMenu { .. } => 1,
        AgentState::ProviderCapacity { .. } | AgentState::QuotaExhausted { .. } => 2,
        AgentState::Working => 3,
        AgentState::Idle | AgentState::Starting => 4,
        _ => 5,
    }
}

fn provider_matches_cli(provider: &str, cli: CliKind) -> bool {
    let p = provider.to_ascii_lowercase();
    match cli {
        CliKind::Claude => p.contains("anthropic") || p.contains("claude"),
        CliKind::Codex => p.contains("openai") || p.contains("codex"),
        CliKind::Antigravity => p.contains("google") || p.contains("agy"),
        CliKind::Pi => p.contains("pi") || p.contains("endpoint"),
        CliKind::Command => false,
    }
}

fn cli_short(cli: CliKind) -> &'static str {
    match cli {
        CliKind::Claude => "claude",
        CliKind::Codex => "codex",
        CliKind::Antigravity => "agy",
        CliKind::Pi => "pi",
        CliKind::Command => "cmd",
    }
}

fn agent_subline(agent: &AgentView) -> String {
    match &agent.state {
        AgentState::WaitingApproval(b) => format!("Approval: {}", b.tool.as_deref().unwrap_or("command")),
        AgentState::ProviderCapacity { retry_after_secs, .. } => format!("503 capacity · retry {}s", retry_after_secs.unwrap_or(15)),
        AgentState::QuotaExhausted { provider, .. } => format!("Quota exhausted ({provider})"),
        AgentState::AuthExpired { provider, .. } => format!("Auth expired ({provider})"),
        AgentState::ResumeMismatch { .. } => "Resume mismatch".into(),
        AgentState::Exited { code } if *code != 0 => format!("Exited ({code})"),
        _ => {
            let eff = agent.effort.map(|e| e.as_str()).unwrap_or("");
            let prefix = if agent.lineage.read_only_fork { "read-only · " } else { "" };
            if eff.is_empty() {
                format!("{prefix}{} · {:.0}% ctx", agent.state.short_label(), agent.usage.context_pct)
            } else {
                format!("{prefix}{} · {eff} · {:.0}% ctx", agent.state.short_label(), agent.usage.context_pct)
            }
        }
    }
}

fn format_tokens(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{:.1}k", n as f64 / 1_000.0)
    } else {
        n.to_string()
    }
}

fn main() {
    olo_crash::install();
    assets::register_bundled();

    // Detect standalone operation (no Olo compositor socket or explicit --standalone).
    let args: Vec<String> = std::env::args().skip(1).collect();
    let standalone_flag = args.iter().any(|a| a == "--standalone");
    let no_olo_socket = std::env::var_os("OLO_SOCKET").is_none_or(|v| v.is_empty());
    let is_standalone = standalone_flag || no_olo_socket;
    let standalone_mode = if is_standalone {
        let env_theme = std::env::var("OLO_THEME").ok().filter(|s| !s.is_empty());
        let cfg = load_config();
        let chosen = env_theme.as_deref().or(cfg.standalone_theme.as_deref());
        Some(match chosen {
            Some("light") => ThemeMode::Light,
            _ => ThemeMode::Dark,
        })
    } else {
        None
    };

    let restored: Option<SavedWindowState> = olo_kit::restored_state().and_then(|s| serde_json::from_str(&s).ok());

    olo_kit::run(APP_ID, move |_app| {
        // Apply standalone theme AFTER `olo_kit::run` invokes `theme::init()` so it is never overwritten!
        if let Some(mode) = standalone_mode {
            theme::set_standalone_mode(mode);
        }
        let opts = WindowOptions { min_size: Some((MIN_WIDTH, MIN_HEIGHT)), keep_size: Some(SharedString::from("main")), ..WindowOptions::new("Olo Agent Factory", 1060.0, 680.0) };
        open_window(opts, move |cx| FactoryApp::new(restored, cx));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn demo_fixture_covers_all_four_harnesses_and_matches_totals() {
        let b = demo::build_demo();
        let clis: std::collections::HashSet<CliKind> = b.agents.iter().map(|a| a.cli).collect();
        assert!(clis.contains(&CliKind::Claude));
        assert!(clis.contains(&CliKind::Codex));
        assert!(clis.contains(&CliKind::Antigravity));
        assert!(clis.contains(&CliKind::Pi));
        assert_eq!(b.pool.total_requests_hour, b.pool.accounts.iter().map(|a| a.requests_hour).sum::<u64>());
        assert_eq!(b.pool.total_tokens_today, b.pool.accounts.iter().map(|a| a.tokens_today).sum::<u64>());
        assert!(!b.screens.is_empty());
        assert!(decode_png_frame("scr-qa01", &b.screen_png).is_some());
        assert_eq!(transport::parse_ssh_address("olo-agent-factory@host.example:2222"), ("olo-agent-factory".into(), "host.example".into(), 2222));
        assert_eq!(format_tokens(4_820_000), "4.8M");
    }
}
