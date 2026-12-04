//! Rich typed agent states, structured approval/question boxes, usage, and telemetry.

use serde::{Deserialize, Serialize};

use crate::types::{CliKind, Effort, LaneSpec, SessionLineage};

/// One selectable option inside a structured approval box.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalChoice {
    pub index: usize,
    pub label: String,
    /// True for choices like "Yes, and don't ask again" / permission-mode escalations.
    /// Requires explicit `--allow-mode-change` to select.
    pub changes_mode: bool,
    /// True for single-action "Yes / Allow once" choices.
    pub safe_once: bool,
    /// True for rejection / cancel choices.
    pub is_reject: bool,
}

/// Structured approval dialog extracted by `olo-factoryd` (never an empty generic question).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalBox {
    pub approval_id: String,
    #[serde(default)]
    pub tool: Option<String>,
    #[serde(default)]
    pub command: Option<String>,
    pub summary: String,
    pub choices: Vec<ApprovalChoice>,
    pub raw_box: String,
    pub raised_at: i64,
    #[serde(default)]
    pub reraise_count: u32,
}

/// Structured non-approval question (either blocking or Codex mid-turn queued).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionBox {
    pub question_id: String,
    pub prompt: String,
    #[serde(default)]
    pub options: Vec<String>,
    /// True when the harness queued this question while a turn is still running (e.g. Codex).
    #[serde(default)]
    pub queued: bool,
    pub raised_at: i64,
}

/// First-class typed agent state persisted in `olo-factoryd`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AgentState {
    Starting,
    Working,
    Idle,
    Done,
    Draining {
        requested_at: i64,
        acked: bool,
    },
    Paused {
        acked: bool,
    },
    #[default]
    Stopped,
    Exited {
        code: i32,
    },
    /// Unknown liveness is ALWAYS treated conservatively as running (never auto-respawned on top).
    Unknown {
        reason: String,
    },
    WaitingApproval(ApprovalBox),
    WaitingQuestion(QuestionBox),
    /// Codex question queued while a turn is still running.
    QueuedQuestion(QuestionBox),
    /// Codex slow-response model-switch menu (never auto-picks faster model unless policy allows).
    SlowResponseMenu {
        options: Vec<String>,
        raised_at: i64,
    },
    /// Transient capacity error (e.g. Antigravity HTTP 503): retryable per job, NOT a quota pause.
    ProviderCapacity {
        provider: String,
        retry_after_secs: Option<u64>,
        detail: String,
    },
    /// True provider account quota exhaustion (triggers tree-wide quota pause policy).
    QuotaExhausted {
        provider: String,
        account: Option<String>,
        reset_at: Option<i64>,
        detail: String,
    },
    /// Expired provider authentication (hard rule: daemon NEVER auto-types login commands).
    AuthExpired {
        provider: String,
        account: Option<String>,
        detail: String,
    },
    ContentFiltered {
        detail: String,
    },
    /// Two-stage verified resume detected the harness opened a different conversation.
    ResumeMismatch {
        expected: String,
        actual: String,
    },
}

impl AgentState {
    /// Conservative liveness check: `Unknown` counts as live/running so `up` never duplicates it.
    pub fn is_live(&self) -> bool {
        !matches!(self, Self::Stopped | Self::Exited { .. } | Self::Done)
    }

    /// True when an approval, question, slow-response menu, or auth prompt needs attention.
    pub fn needs_attention(&self) -> bool {
        matches!(
            self,
            Self::WaitingApproval(_)
                | Self::WaitingQuestion(_)
                | Self::QueuedQuestion(_)
                | Self::SlowResponseMenu { .. }
                | Self::AuthExpired { .. }
                | Self::QuotaExhausted { .. }
                | Self::ResumeMismatch { .. }
        )
    }

    /// True when a standing interactive dialog box is on screen (blocks unsafe verbs like compact).
    pub fn on_box(&self) -> bool {
        matches!(self, Self::WaitingApproval(_) | Self::WaitingQuestion(_) | Self::QueuedQuestion(_) | Self::SlowResponseMenu { .. })
    }

    pub fn short_label(&self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Working => "working",
            Self::Idle => "idle",
            Self::Done => "done",
            Self::Draining { acked: true, .. } => "drained",
            Self::Draining { acked: false, .. } => "draining",
            Self::Paused { acked: true } => "paused",
            Self::Paused { acked: false } => "pausing",
            Self::Stopped => "stopped",
            Self::Exited { .. } => "exited",
            Self::Unknown { .. } => "unknown",
            Self::WaitingApproval(_) => "approval",
            Self::WaitingQuestion(_) => "question",
            Self::QueuedQuestion(_) => "queued-q",
            Self::SlowResponseMenu { .. } => "slow-menu",
            Self::ProviderCapacity { .. } => "capacity",
            Self::QuotaExhausted { .. } => "quota",
            Self::AuthExpired { .. } => "auth-expired",
            Self::ContentFiltered { .. } => "filtered",
            Self::ResumeMismatch { .. } => "resume-mismatch",
        }
    }
}

/// Self-declared wait state set by an agent via `of wait-state` so leads/sweeps
/// distinguish "waiting for lead" from "waiting on own build/checks".
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "detail", rename_all = "snake_case")]
pub enum WaitState {
    #[default]
    Working,
    WaitingForLead,
    WaitingForChecks,
    WaitingForLane(String),
    Custom(String),
}

impl WaitState {
    pub fn display(&self) -> String {
        match self {
            Self::Working => "working".into(),
            Self::WaitingForLead => "waiting for lead".into(),
            Self::WaitingForChecks => "waiting for checks".into(),
            Self::WaitingForLane(lane) => format!("waiting for {lane}"),
            Self::Custom(s) => s.clone(),
        }
    }
}

/// Token, context, cache, and provider-account quota usage.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct UsageStats {
    #[serde(default)]
    pub context_used_tokens: u64,
    #[serde(default)]
    pub context_limit_tokens: u64,
    #[serde(default)]
    pub context_pct: f32,
    #[serde(default)]
    pub cache_hit_pct: f32,
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub quota_remaining_pct: Option<f32>,
    #[serde(default)]
    pub quota_reset_at: Option<i64>,
}

/// Live OS resource telemetry for an agent's process tree / cgroup.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ResourceStats {
    #[serde(default)]
    pub cpu_pct: f32,
    #[serde(default)]
    pub rss_bytes: u64,
    #[serde(default)]
    pub proc_count: u32,
}

/// Full live snapshot of one agent node for `of list --json` and the desktop UI sidebar.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentView {
    pub agent_id: String,
    pub handle: String,
    pub tree_id: String,
    #[serde(default)]
    pub parent_handle: Option<String>,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    pub cli: CliKind,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<Effort>,
    pub cwd: String,
    #[serde(default)]
    pub provider_account: Option<String>,
    pub state: AgentState,
    #[serde(default)]
    pub wait_state: WaitState,
    #[serde(default)]
    pub status_note: Option<String>,
    #[serde(default)]
    pub lineage: SessionLineage,
    #[serde(default)]
    pub usage: UsageStats,
    #[serde(default)]
    pub resources: ResourceStats,
    #[serde(default)]
    pub lane: LaneSpec,
    #[serde(default)]
    pub owner_label: Option<String>,
    #[serde(default)]
    pub has_pty: bool,
    #[serde(default)]
    pub pty_id: Option<String>,
    #[serde(default)]
    pub pid: Option<u32>,
    #[serde(default)]
    pub screen_id: Option<String>,
    #[serde(default)]
    pub last_message: Option<String>,
    #[serde(default)]
    pub pinned_inbox_count: usize,
    #[serde(default)]
    pub auto_approve: bool,
    #[serde(default)]
    pub keep_going: bool,
    #[serde(default)]
    pub full_permissions: bool,
    #[serde(default)]
    pub allow_sudo: bool,
    pub updated_at: i64,
}
