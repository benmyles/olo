//! The Vault's SSH keys, as each agent's SSH agent offers them and signs with them
//! (`agent_keys`): a key in a project's Vault signs for every agent of the project, here in
//! the daemon, and is never given out. That keeps it out of what an agent reads and writes
//! (its transcript goes to a model's provider); it is no wall: an agent runs as the
//! account that owns the Vault's key and database.

use olo_armada_proto::VaultFieldPayload;
use olo_ssh_sign::{looks_like_private_key, private_key, public_blob};

use crate::db::StoredAgent;
use crate::engine::ArmadaEngine;

/// Of `fields`, the one `name` names: the field whose key it is, else the one field it is
/// the label of (none where it labels two: which was meant isn't known). (The first by key
/// or by label was taken: a field labelled "password" ahead of the one keyed so was read,
/// and typed into a screen, for it.)
pub(crate) fn field_named(mut fields: Vec<VaultFieldPayload>, name: &str) -> Option<VaultFieldPayload> {
    if let Some(at) = fields.iter().position(|f| f.key.eq_ignore_ascii_case(name)) {
        return Some(fields.swap_remove(at));
    }
    let mut labelled = fields.into_iter().filter(|f| f.label.eq_ignore_ascii_case(name));
    let one = labelled.next()?;
    labelled.next().is_none().then_some(one)
}

impl ArmadaEngine {
    /// The fields of item `item_id` of `agent`'s project's Vault, every one (None: the
    /// project has no such item, or no longer: an item of another project's is none).
    fn usable_fields(&self, agent: &StoredAgent, item_id: &str) -> Option<Vec<VaultFieldPayload>> {
        let tree = &agent.manifest.tree_id;
        let stored = self.db.get_vault_item(tree, item_id).ok()?;
        self.vault_crypto.unseal_fields(tree, item_id, &stored.sealed_fields).ok()
    }

    /// The SSH keys of `agent`'s project's Vault, each as (public key blob, what it is
    /// called, its item): every agent of the project has every one. A key sealed with a
    /// passphrase is left out (nobody is here to type it).
    pub fn vault_ssh_keys(&self, agent: &StoredAgent) -> Vec<(Vec<u8>, String, String)> {
        let Ok(items) = self.db.list_vault_items(&agent.manifest.tree_id) else { return Vec::new() };
        let mut out = Vec::new();
        for item in items {
            let Some(fields) = self.usable_fields(agent, &item.item_id) else { continue };
            for f in fields.iter().filter(|f| looks_like_private_key(&f.value)) {
                if let Some(blob) = private_key(&f.value).ok().as_ref().and_then(public_blob) {
                    out.push((blob, item.title.clone(), item.item_id.clone()));
                }
            }
        }
        out
    }

    /// `data` signed for agent `agent_id` with the key of Vault item `item_id` whose public
    /// blob is `blob`, `flags` as the agent protocol gives them. Whether it may is asked
    /// again now (the item removed, or the agent pruned, a moment ago holds), and each
    /// signature is kept in the audit log.
    pub fn vault_sign(&self, agent_id: &str, item_id: &str, blob: &[u8], data: &[u8], flags: u32) -> Result<Vec<u8>, String> {
        let agent = self.db.get_agent_by_id(agent_id).map_err(|_| "the agent is no longer kept".to_owned())?;
        let fields = self.usable_fields(&agent, item_id).ok_or("the key is no longer in the agent’s project’s Vault")?;
        for f in fields.iter().filter(|f| looks_like_private_key(&f.value)) {
            let Ok(key) = private_key(&f.value) else { continue };
            if public_blob(&key).as_deref() != Some(blob) {
                continue;
            }
            let signature = olo_ssh_sign::sign(&key, data, flags)?;
            // (Asked again with it made: the item removed, or the agent pruned, while it was
            // being made holds. And a signature the audit log doesn't keep isn't given.)
            let still = self.db.get_agent_by_id(agent_id).ok().and_then(|now| self.usable_fields(&now, item_id));
            if !still.is_some_and(|now| now.iter().any(|g| g.key == f.key)) {
                return Err("the key is no longer in the agent’s project’s Vault".into());
            }
            let weak = olo_ssh_sign::weak_algorithm(&key);
            self.db
                .record_audit(
                    None,
                    "vault_ssh_sign",
                    &format!("{}/{}", agent.manifest.tree_id, agent.manifest.handle),
                    serde_json::json!({ "item_id": item_id, "field": f.key, "weak_algorithm": weak }),
                )
                .map_err(|_| "the signature couldn’t be kept in the audit log, so it isn’t given".to_owned())?;
            return Ok(signature);
        }
        Err("the item has no such key".into())
    }

    /// Fields as they may be given out: a private SSH key never is (it is used through the
    /// agent's SSH agent); its public key is given in its place.
    pub(crate) fn without_private_keys(fields: Vec<VaultFieldPayload>) -> Vec<VaultFieldPayload> {
        fields
            .into_iter()
            .map(|mut f| {
                if looks_like_private_key(&f.value) {
                    let public = olo_ssh_sign::derived(&f.value).map(|d| d.public).unwrap_or_default();
                    f.key = format!("{}_public", f.key);
                    f.label = format!("{} (public)", f.label);
                    // (The private key wiped where it is, then replaced: assigned over, it
                    // was freed as it was, and only its replacement was wiped.)
                    let mut private = std::mem::replace(&mut f.value, public);
                    zeroize::Zeroize::zeroize(&mut private);
                    f.secret = false;
                }
                f
            })
            .collect()
    }

    /// The agent a screen is for, as (tree, handle): the agent that started it.
    pub(crate) fn screen_owner(&self, screen_id: &str) -> Option<(String, String)> {
        let (_, run) = screen_id.rsplit_once('@')?;
        self.endpoints.all().into_iter().find(|ep| ep.run.file_name().is_some_and(|n| n.to_string_lossy() == run)).map(|ep| (ep.tree_id.clone(), ep.handle.clone()))
    }
}
