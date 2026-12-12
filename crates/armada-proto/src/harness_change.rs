//! Preview and confirmation of an existing agent's new launch settings.

use serde::{Deserialize, Serialize};

use crate::{CliKind, Effort};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HarnessEffort {
    #[default]
    Keep,
    Default,
    Set(Effort),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HarnessChoice {
    pub cli: CliKind,
    pub model: Option<String>,
    #[serde(default)]
    pub effort: HarnessEffort,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HarnessSettings {
    pub cli: CliKind,
    pub model: Option<String>,
    pub effort: Option<Effort>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HarnessPreview {
    pub agent_id: String,
    pub source: HarnessSettings,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_reported_model: Option<String>,
    pub target: HarnessSettings,
    pub running: bool,
    pub restart_now: bool,
    pub auto_approve_off: bool,
    pub token_pool_off: bool,
    pub account_connectors_off: bool,
    pub account_connectors_always: bool,
    #[serde(default)]
    pub removed: RemovedLaunch,
}

/// The preview and audit record name the removed settings without their values.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemovedLaunch {
    /// Some with no names means the entry had only unnamed arguments.
    pub flags: Option<Vec<String>>,
    pub env: Vec<String>,
    pub provider_account: bool,
    pub allow_rules: usize,
}

impl HarnessPreview {
    pub fn changes_harness(&self) -> bool {
        self.source.cli != self.target.cli
    }
}

/// Effort levels Armada can pass to the harness. The provider may further limit the model.
pub fn supports_effort(cli: CliKind, effort: Effort) -> bool {
    match cli {
        CliKind::Claude | CliKind::Codex | CliKind::Antigravity => true,
        CliKind::Pi => effort != Effort::Max,
        CliKind::Command => false,
    }
}
