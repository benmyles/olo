//! A person's preview and confirmation of an existing agent's new launch settings.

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
    #[serde(default)]
    pub allow_rules_off: usize,
    pub token_pool_off: bool,
    pub account_connectors_off: bool,
    pub account_connectors_always: bool,
    /// Only the number of customized launch values saved with the old harness.
    pub old_launch_values: usize,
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
