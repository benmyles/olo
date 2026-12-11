//! A person's change to a coding agent's launch settings.

use olo_armada_proto::harness_change::{HarnessChoice, HarnessEffort, HarnessPreview, HarnessSettings, supports_effort};
use olo_armada_proto::{AgentState, CallerContext, CliKind, Request, ResponseData};
use serde_json::json;

use super::{ArmadaEngine, RunWork, settle_model};
use crate::db::StoredAgent;

type Refusal = (String, String);

fn refused(code: &str, why: impl Into<String>) -> Refusal {
    (code.to_owned(), why.into())
}

fn source_env(key: &str) -> bool {
    olo_armada_pty::pty::PROVIDER_KEYS.contains(&key)
        || ["ANTHROPIC_", "CLAUDE_", "OPENAI_", "CODEX_", "GEMINI_", "ANTIGRAVITY_", "PI_CODING_AGENT_"].iter().any(|prefix| key.starts_with(prefix))
}

/// Codex's own `resume --help` documents `--model` on that subcommand. A model
/// option on the main command alone does not say which model wins when resuming.
fn resume_with_model(cli: CliKind) -> bool {
    cli == CliKind::Codex
}

impl ArmadaEngine {
    pub(super) fn harness_request(&self, caller: &CallerContext, request: Request) -> Result<ResponseData, Refusal> {
        let actor = self.acting(caller)?;
        if actor.handle.is_some() {
            return Err(refused("forbidden", "A person changes an agent’s harness or model"));
        }
        match request {
            Request::AgentHarnessPreview { tree_id, handle, choice } => {
                let agent = self.db.get_agent(&tree_id, &handle).map_err(|e| e.refusal())?;
                self.harness_preview(&agent, choice).map(ResponseData::HarnessPreview)
            }
            Request::AgentHarnessChange { tree_id, handle, choice, confirmed, restart_now } => {
                let mut held = self.hold_run_queued(&tree_id, &handle, RunWork::ChangeHarness);
                let mut agent = self.db.get_agent(&tree_id, &handle).map_err(|e| e.refusal())?;
                let preview = self.harness_preview(&agent, choice)?;
                if preview != confirmed {
                    return Err(refused("harness_preview_changed", "The agent or its settings changed. Review the change again."));
                }
                if preview.changes_harness() {
                    return Err(refused("harness_change_unavailable", "This host cannot start a different harness for an existing agent."));
                }
                if restart_now {
                    if !preview.restart_now {
                        return Err(refused("harness_next_start", "This agent can take the model at its next start. Restart Now is unavailable."));
                    }
                    if let Some(why) = self.start_asks(&mut agent) {
                        return Err(why);
                    }
                    self.withdraw_start(&mut held);
                    self.stop_run_held(&tree_id, &handle, agent.manifest.cli, &agent.state);
                }
                let agent = self
                    .db
                    .update_agent(&tree_id, &handle, |agent| {
                        agent.manifest.model.clone_from(&preview.target.model);
                        agent.manifest.effort = preview.target.effort;
                        if restart_now {
                            agent.state = AgentState::Stopped;
                        }
                    })
                    .map_err(|e| e.refusal())?;
                self.told(&agent);
                self.harness_changed(caller, &actor, &agent, &preview);
                if restart_now {
                    return self.start_held(&tree_id, &handle, caller, &held, &actor).map(ResponseData::Agent).map_err(|(code, why)| (code, format!("The new settings were saved. {handle} is stopped: {why}")));
                }
                Ok(ResponseData::Agent(self.view_of(&agent)))
            }
            _ => unreachable!("only harness changes are dispatched here"),
        }
    }

    fn harness_preview(&self, agent: &StoredAgent, mut choice: HarnessChoice) -> Result<HarnessPreview, Refusal> {
        let manifest = &agent.manifest;
        let cli = manifest.cli;
        let different = cli != choice.cli;
        if cli == CliKind::Command || choice.cli == CliKind::Command {
            return Err(refused("not_a_harness", "Choose a coding harness for an agent. A command or terminal cannot change harness."));
        }
        if agent.lineage.read_only_fork {
            return Err(refused("fork_read_only", "A read-only fork cannot change its harness or model."));
        }
        if self.agy_auth.find_cli_binary(choice.cli).is_none() {
            return Err(refused("cli_missing", format!("{} is not installed on this host.", choice.cli.display_name())));
        }
        settle_model(&mut choice.model)?;
        let effort = match choice.effort {
            HarnessEffort::Keep => manifest.effort.filter(|effort| supports_effort(choice.cli, *effort)),
            HarnessEffort::Default => None,
            HarnessEffort::Set(effort) if supports_effort(choice.cli, effort) => Some(effort),
            HarnessEffort::Set(effort) => return Err(refused("effort_unavailable", format!("{} does not take {} effort. Choose an available effort or its default.", choice.cli.display_name(), effort.as_str()))),
        };
        let policy = &manifest.policy;
        if different {
            if !policy.deny_tools.is_empty() || policy.sandbox.is_some() || crate::harness::flags_name_a_mode(cli, &manifest.flags) {
                return Err(refused("launch_restriction", "The old entry names explicit tool or permission restrictions. Review them before changing to a harness that may be unable to enforce them."));
            }
        } else if manifest.flags.iter().any(|flag| {
            let name = flag.split('=').next().unwrap_or(flag);
            matches!(name, "--model" | "-m" | "--effort" | "--thinking") || flag.contains("model_reasoning_effort=") || flag.starts_with("model=")
        }) {
            return Err(refused("launch_model_flag", "This entry sets its model or effort in custom flags. Remove that flag with oa agent set before choosing a new model or effort."));
        }
        let running = self.ptys.get(&manifest.tree_id, &manifest.handle).is_some_and(|s| s.is_alive());
        let waiting = self.start_waits.lock().unwrap_or_else(|e| e.into_inner()).contains_key(&(manifest.tree_id.clone(), manifest.handle.clone()));
        Ok(HarnessPreview {
            agent_id: agent.agent_id.clone(),
            source: HarnessSettings { cli, model: manifest.model.clone(), effort: manifest.effort },
            target: HarnessSettings { cli: choice.cli, model: choice.model, effort },
            running: running || waiting,
            restart_now: !different
                && resume_with_model(cli)
                && agent.lineage.unsure.is_none()
                && (agent.lineage.conversation_id.is_some() || manifest.conversation_id.is_some()),
            auto_approve_off: different && policy.auto_approve && !choice.cli.auto_approve_answers(),
            token_pool_off: different && policy.allow_token_pool && crate::pool::provider_of(choice.cli).is_none(),
            account_connectors_off: different && policy.account_mcp && choice.cli == CliKind::Pi,
            account_connectors_always: different && !crate::harness::account_mcp_switch(choice.cli),
            old_launch_values: if different { manifest.flags.len() + manifest.env.keys().filter(|key| source_env(key)).count() + usize::from(manifest.provider_account.is_some()) } else { 0 },
        })
    }

    fn harness_changed(&self, caller: &CallerContext, actor: &super::activity::Actor, agent: &StoredAgent, preview: &HarnessPreview) {
        let tree = &agent.manifest.tree_id;
        let handle = &agent.manifest.handle;
        let name = |settings: &HarnessSettings| format!("{} ({})", settings.cli.display_name(), settings.model.as_deref().unwrap_or("CLI default"));
        let detail = json!({ "did": "changed_harness_or_model", "from": preview.source, "to": preview.target });
        self.person_acted(tree, handle, actor, None, &format!("changed {handle} from {} to {}", name(&preview.source), name(&preview.target)), detail.clone());
        let _ = self.db.record_audit(caller.user.as_ref(), "agent_harness_change", &format!("{tree}/{handle}"), detail);
    }
}
