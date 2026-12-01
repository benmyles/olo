//! The desktop pool's side of the pools on Rex hosts
//! (`gateway::hosted`, `host`): the host's program put there over SSH
//! and run as the account's own service, the accounts carried to it
//! whenever they change here, a newer sign-in borrowed from it, and
//! how each host's pool stands, for the Token Pool's window and Rex's.
//!
//! The pool reaches a host itself, over SSH with the client Rex uses
//! (`olo_rex_client`: the person's keys, the host's key as Rex came to
//! know it), whether Rex is open or not: the accounts change when they
//! change, and a sign-in comes due when it comes due. Everything said
//! to the host's pool is one line to its own `olo-pool-host ctl`
//! there, and its answer.
//!
//! What it knows is kept in `pool-hosts.json` beside the vault (which
//! hosts have a pool, and what each was last carried): no secret is in
//! it.

use olo_sync::Mutex;
use std::{
    collections::{BTreeMap, HashMap},
    hash::{Hash, Hasher},
    sync::Arc,
    time::Duration,
};

use olo_rex_client::{SshSessionPool, SshTarget};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::gateway::{Carried, ClaimAsk, Claimed, Claimer, Hosting, Lender, Shared};
use crate::host::Ask;
use crate::model::{Credential, Provider, RemoteClaim, now};

/// The host's program, built for one kind of host.
#[derive(Clone, Copy, Debug)]
pub struct Build {
    /// What `uname -m` may say there.
    pub machines: &'static [&'static str],
    pub bytes: &'static [u8],
}

/// Where the program and its service live in the account's home.
const DIR: &str = ".local/share/olo/pool";
const UNIT: &str = "olo-pool.service";

/// How a host's pool stands, as the windows show it.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Stands {
    pub id: String,
    pub name: String,
    pub address: String,
    /// The person has a pool there (installed from here).
    pub wanted: bool,
    /// What is being done to it now ("Installing", "Carrying the
    /// accounts", "Removing").
    pub doing: Option<String>,
    /// Why the last thing asked of it didn't go.
    pub error: Option<String>,
    /// And trying again can't mend it (Olo has no pool for that kind
    /// of host).
    pub hopeless: bool,
    /// The accounts there are the accounts here.
    pub in_step: bool,
    /// Since when they aren't (seconds since the epoch).
    pub behind_since: Option<i64>,
    /// When they were last carried.
    pub carried_at: Option<i64>,
    /// How the host's pool said it stands, when it last answered
    /// (`Shared::hosted_status`: its accounts, requests and use).
    pub status: Option<Value>,
    /// When that was.
    pub heard_at: Option<i64>,
    /// The number of what's being done to it (`doing`), or was last: what
    /// follows a doing of its own to its end, never another begun since
    /// (Astra's second review, 2026-11-28, #46).
    #[serde(default)]
    pub op: u64,
    /// Its pool is from before "Never Use Usage Credits", which is on here:
    /// `error` says so, whole, and that it's installed again to follow it
    /// (`legacy_credits`); never tried again by itself.
    #[serde(default)]
    pub unsupported: bool,
}

/// What's said of a host's pool from before "Never Use Usage Credits" while
/// it's on here (`never`): its last answer (`status`) says nothing of it.
/// None where the pool follows it, or it's off. One rule for the carry, the
/// look and the list, from the policy and what the host says it can do,
/// never from a transfer's digest or error (Astra's and Neon's third
/// reviews, 2026-11-29, #26 and #5: a look cleared the warning, and the
/// host was shown up to date while it spent usage credits).
pub fn legacy_credits(never: bool, status: Option<&Value>, name: &str) -> Option<String> {
    (never && status.is_some_and(|s| s.get("never_credits").is_none())).then(|| format!("{name}’s pool is older than this Olo and may still use usage credits. Install it again to update it."))
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Kept {
    #[serde(default)]
    wanted: bool,
    /// The program put there, by its build's name ([`Hosts::build_id`]):
    /// another than the one this Olo carries, after an upgrade of Olo,
    /// and the new one is put there by itself.
    #[serde(default)]
    build: Option<String>,
    /// What was last carried and taken, by its digest; and when.
    #[serde(default)]
    carried: Option<u64>,
    #[serde(default)]
    carried_at: Option<i64>,
    #[serde(default)]
    behind_since: Option<i64>,
}

#[derive(Default)]
struct State {
    /// The hosts Rex knows that are reached over SSH: id, name, address.
    known: Vec<(String, String, String)>,
    kept: BTreeMap<String, Kept>,
    live: HashMap<String, Live>,
    /// How many things have been begun on hosts (`Live::op`).
    ops: u64,
}

#[derive(Default, Clone)]
struct Live {
    doing: Option<String>,
    /// Which thing begun is `doing`: only that one, ended, ends it.
    op: u64,
    error: Option<String>,
    hopeless: bool,
    status: Option<Value>,
    heard_at: Option<i64>,
    /// When it is next tried by itself, while it is behind.
    retry_in: Option<u64>,
    /// Something changed here while it was being done something (a carry
    /// under way): looked at again when that ends, so what changed
    /// meanwhile is carried too (Astra's second review, 2026-11-28, #21:
    /// the change was skipped as the host was busy, and the carry under
    /// way said it in step).
    pending: bool,
}

/// How carrying to a host went, where it didn't fail.
#[derive(Debug, PartialEq)]
enum Carry {
    /// Carried, and taken.
    Done,
    /// Nothing carried yet: the vault isn't open, or a sign-in just taken
    /// in isn't in it (carried once it is).
    Deferred,
    /// Carried, but the host's pool can't keep to something carried (the
    /// person's "Never Use Usage Credits": a pool from before it): said,
    /// and not tried again until something changes.
    Unsupported(String),
}

/// What's begun on a host (`Hosts::begin`), let go if it never ends: its
/// task dropped unfinished (the runtime gone under it), it's ended as
/// stopped, never left under way for good (Astra's second review,
/// 2026-11-28, #20).
struct Doing {
    hosts: Arc<Hosts>,
    id: String,
    op: u64,
    ended: bool,
}

impl Doing {
    /// Ended, as `error` says: whether something changed here while it was
    /// under way (`Live::pending`), taken with it under one lock, for the
    /// caller to carry once it's let go.
    fn end(mut self, error: Option<String>) -> bool {
        self.ended = true;
        Hosts::ended(&mut self.hosts.state.lock().unwrap(), &self.id, self.op, error)
    }
}

impl Drop for Doing {
    fn drop(&mut self) {
        if !self.ended {
            let pending = Hosts::ended(&mut self.hosts.state.lock().unwrap(), &self.id, self.op, Some("It stopped before it finished.".into()));
            self.hosts.told();
            if pending {
                self.hosts.carry_soon();
            }
        }
    }
}

/// The pools on hosts, for one desktop pool.
pub struct Hosts {
    shared: Arc<Shared>,
    ssh: Arc<SshSessionPool>,
    builds: Vec<Build>,
    /// The carried program's name there (its build's own).
    build_id: String,
    /// Whether host state is read from and persisted to `pool-hosts.json`.
    persist: bool,
    state: Mutex<State>,
    changed: Box<dyn Fn() + Send + Sync>,
}

fn file() -> std::path::PathBuf {
    olo_xdg::config_dir().join("pool-hosts.json")
}

impl Hosts {
    /// Purely in-memory host manager for `OLO_POOL_DEMO` (never reads or
    /// writes `pool-hosts.json` and attaches no live SSH lender/claimer).
    pub fn demo(shared: Arc<Shared>, changed: impl Fn() + Send + Sync + 'static) -> Arc<Hosts> {
        Arc::new(Hosts {
            shared,
            ssh: Arc::new(SshSessionPool::default()),
            builds: Vec::new(),
            build_id: "demo".into(),
            persist: false,
            state: Mutex::new(State::default()),
            changed: Box::new(changed),
        })
    }

    /// `builds`: the host's program as the app carries it; `build_id`:
    /// its name (letters and digits). `changed` is called, from any
    /// thread, when a host stands differently.
    pub fn start(shared: Arc<Shared>, builds: Vec<Build>, build_id: &str, changed: impl Fn() + Send + Sync + 'static) -> Arc<Hosts> {
        let kept = std::fs::read(file()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        let hosts = Arc::new(Hosts {
            shared: shared.clone(),
            ssh: Arc::new(SshSessionPool::default()),
            builds,
            build_id: build_id.chars().filter(char::is_ascii_alphanumeric).collect(),
            persist: true,
            state: Mutex::new(State { kept, ..State::default() }),
            changed: Box::new(changed),
        });
        // A newer sign-in for an account kept on a host: asked of it.
        let weak = Arc::downgrade(&hosts);
        let lender: Lender = Arc::new(move |host, id, at_least| {
            let weak = weak.clone();
            Box::pin(async move {
                let hosts = weak.upgrade().ok_or("the pool is closing")?;
                hosts.lend(&host, &id, at_least).await
            })
        });
        shared.set_lender(Some(lender));
        // Reset credit claims for accounts kept on a host: delegated to its keeper.
        let weak = Arc::downgrade(&hosts);
        let claimer: Claimer = Arc::new(move |host, ask| {
            let weak = weak.clone();
            Box::pin(async move {
                let hosts = weak.upgrade().ok_or_else(|| Claimed::NotNow("the pool is closing".into()))?;
                hosts.redeem(&host, ask).await
            })
        });
        shared.set_claimer(Some(claimer));
        shared.set_hosting(Some(hosts.clone() as Arc<dyn Hosting>));
        // The accounts changed here: carried, a moment after.
        let weak = Arc::downgrade(&hosts);
        shared.on_accounts(move || {
            if let Some(hosts) = weak.upgrade() {
                hosts.carry_soon();
            }
        });
        hosts
    }

    /// `op` begun on host `id` let go again, nothing there to do it (the
    /// gateway's runtime isn't running): why.
    fn not_running(&self, id: &str, op: u64) -> String {
        let why = "Token Pool’s service isn’t running, so nothing can be done to a host now.".to_owned();
        let _ = Self::ended(&mut self.state.lock().unwrap(), id, op, None);
        self.told();
        why
    }

    /// The hosts Rex knows (Preferences ▸ Rex): those reached over SSH
    /// can have a pool.
    pub fn set_known(self: &Arc<Self>, hosts: Vec<(String, String, String)>) {
        let known: Vec<_> = hosts.into_iter().filter(|(_, _, address)| address.starts_with("ssh://")).collect();
        let changed = {
            let mut st = self.state.lock().unwrap();
            let changed = st.known != known;
            st.known = known;
            changed
        };
        if changed {
            self.told();
            self.carry_soon();
        }
    }

    /// Every host that can have a pool, and how its pool stands.
    pub fn list(&self) -> Vec<Stands> {
        let never = self.shared.never_credits();
        let st = self.state.lock().unwrap();
        st.known
            .iter()
            .map(|(id, name, address)| {
                let kept = st.kept.get(id).cloned().unwrap_or_default();
                let live = st.live.get(id).cloned().unwrap_or_default();
                let unsupported = kept.wanted.then(|| legacy_credits(never, live.status.as_ref(), name)).flatten();
                Stands {
                    id: id.clone(),
                    name: name.clone(),
                    address: address.trim_start_matches("ssh://").to_owned(),
                    wanted: kept.wanted,
                    doing: live.doing,
                    unsupported: unsupported.is_some(),
                    // (In step only with nothing wrong: no error, and none of
                    // the setting it can't keep to.)
                    in_step: kept.wanted && kept.behind_since.is_none() && kept.carried.is_some() && live.error.is_none() && unsupported.is_none() && self.shared.unaccepted_handovers(id).is_empty(),
                    error: live.error.or(unsupported),
                    hopeless: live.hopeless,
                    behind_since: kept.behind_since,
                    carried_at: kept.carried_at,
                    status: live.status,
                    heard_at: live.heard_at,
                    op: live.op,
                }
            })
            .collect()
    }

    fn save(&self) {
        if !self.persist {
            return;
        }
        let kept = self.state.lock().unwrap().kept.clone();
        if let Ok(bytes) = serde_json::to_vec_pretty(&kept) {
            let _ = crate::store::write_private(&file(), &bytes);
        }
    }

    fn target(&self, id: &str) -> Result<SshTarget, String> {
        let address = self.state.lock().unwrap().known.iter().find(|(known, _, _)| known == id).map(|(_, _, address)| address.clone()).ok_or("Rex doesn’t know that host.")?;
        SshTarget::parse(&address).map_err(|e| e.to_string())
    }

    /// Whether the app carries the host's program at all (built
    /// without zig, it carries none: nothing can be installed).
    pub fn carried(&self) -> bool {
        self.builds.iter().any(|b| !b.bytes.is_empty())
    }

    fn name(&self, id: &str) -> String {
        Self::name_in(&self.state.lock().unwrap(), id)
    }

    /// [`Self::name`], the state locked already (Astra's second review,
    /// 2026-11-28, #19: asked while it was held, it waited on itself).
    fn name_in(st: &State, id: &str) -> String {
        st.known.iter().find(|(known, _, _)| known == id).map(|(_, name, _)| name.clone()).unwrap_or_else(|| id.to_owned())
    }

    fn live(&self, id: &str, change: impl FnOnce(&mut Live)) {
        change(self.state.lock().unwrap().live.entry(id.to_owned()).or_default());
        self.told();
    }

    /// How the hosts stand has changed: the app's window is told, and
    /// whoever waits on the gateway's `/pool/hosts?after=`.
    fn told(&self) {
        self.shared.hosts_changed();
        (self.changed)();
    }

    /// A command on the host, as the account, and what it wrote.
    async fn run(&self, target: &SshTarget, command: &str, input: Option<&[u8]>) -> Result<(bool, String), String> {
        let ran = match input {
            Some(input) => self.ssh.put(target, None, command, input).await,
            None => self.ssh.exec(target, None, command, &mut |_| {}).await,
        }
        .map_err(said)?;
        Ok((ran.ok(), ran.output))
    }

    /// One thing sent to the host's `olo-pool-host ctl`, returning `(ok, last_line)`
    /// or the raw [`olo_rex_client::RexError`] so callers can distinguish pre-delivery
    /// transport failures from ambiguous post-delivery drops.
    async fn ctl_raw(&self, target: &SshTarget, ask: &Ask) -> Result<(bool, String), olo_rex_client::RexError> {
        let line = serde_json::to_string(ask).map_err(|e| olo_rex_client::RexError::Ssh(e.to_string()))?;
        let ran = self.ssh.put(target, None, &format!("\"$HOME\"/{DIR}/olo-pool-host ctl"), line.as_bytes()).await?;
        // (An answer longer than one is refused before it's decoded;
        // Astra's second review, #43.)
        if ran.output.len() > 2 * crate::host::MOST_SAID {
            return Err(olo_rex_client::RexError::Ssh("its answer was longer than an answer is".into()));
        }
        let last = ran.output.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or_default().to_owned();
        Ok((ran.ok(), last))
    }

    /// One thing sent to the host's `olo-pool-host ctl`, returning `(ok, last_line)`.
    async fn ctl(&self, target: &SshTarget, ask: &Ask) -> Result<(bool, String), String> {
        self.ctl_raw(target, ask).await.map_err(said)
    }

    /// One thing asked of the host's pool, and its answer.
    async fn ask(&self, target: &SshTarget, ask: &Ask) -> Result<Value, String> {
        let (ok, last) = self.ctl(target, ask).await?;
        if !ok {
            return Err(if last.is_empty() { "The Token Pool there didn’t answer.".to_owned() } else { last.trim_start_matches("olo-pool-host: ").to_owned() });
        }
        let answer: Value = serde_json::from_str(&last).map_err(|_| "The Token Pool there answered something else.".to_owned())?;
        match answer["error"].as_str() {
            Some(why) => Err(why.to_owned()),
            None => Ok(normalised(answer)),
        }
    }

    async fn lend(&self, host: &str, id: &str, at_least: i64) -> Result<Credential, String> {
        let target = self.target(host)?;
        let answer = self.ask(&target, &Ask::Lend { id: id.to_owned(), at_least }).await?;
        serde_json::from_value(answer["credential"].clone()).map_err(|_| "The Token Pool there lent nothing.".to_owned())
    }

    /// Whether `host`'s last reported status is a legacy v1 pool that does not
    /// implement `Ask::Redeem`.
    fn known_legacy(&self, host: &str) -> bool {
        let st = self.state.lock().unwrap();
        let Some(status) = st.live.get(host).and_then(|l| l.status.as_ref()) else { return false };
        status["version"].as_u64().is_some_and(|v| v < 2) && status["redeems"].as_bool() != Some(true)
    }

    async fn redeem(&self, host: &str, ask: ClaimAsk) -> Result<RemoteClaim, Claimed> {
        if self.known_legacy(host) {
            return Err(Claimed::Unsupported("This host runs an older Token Pool that doesn’t support remote reset claiming.".into()));
        }
        let target = self.target(host).map_err(Claimed::Unreachable)?;
        let req = match ask {
            ClaimAsk::Account { id, credit, op_id, timeout_secs, reconcile_only, observed } => {
                Ask::Redeem { id: Some(id), credit, provider: None, family: None, op_id: Some(op_id), timeout_secs, reconcile_only, observed }
            }
            ClaimAsk::For { provider, family, op_id, timeout_secs, reconcile_only, observed } => {
                Ask::Redeem { id: None, credit: None, provider: Some(provider), family: Some(family), op_id: Some(op_id), timeout_secs, reconcile_only, observed }
            }
        };
        let (ok, last) = match self.ctl_raw(&target, &req).await {
            Ok(res) => res,
            Err(e) => return Err(classify_ssh_redeem_error(e)),
        };
        if !ok {
            let why = if last.is_empty() { "The Token Pool there didn’t answer.".to_owned() } else { last.trim_start_matches("olo-pool-host: ").to_owned() };
            if why.contains("The Token Pool isn’t running here") {
                return Err(Claimed::Unreachable(why));
            }
            return Err(Claimed::Unclear(why));
        }
        parse_redeem_reply(&last)
    }

    /// `sent` as the host took it, by what it answered (`status`): the
    /// refresh token of each account it says it keeps gone from here, as
    /// [`Shared::handed_over`] takes it.
    fn taken(mut sent: Carried, status: &Value) -> Carried {
        for a in &mut sent.accounts {
            if a.kept_on.as_deref() == Some(sent.you.as_str())
                && crate::gateway::kept_there(status, &a.id, a.login)
                && let Some(c) = &mut a.credential
            {
                c.refresh = None;
            }
        }
        // (A host from before "Never Use Usage Credits" says nothing of it:
        // never told in step with what it didn't take; #22.)
        if status.get("never_credits").is_none() {
            sent.never_credits = None;
        }
        sent
    }

    /// The digest host `id` is compared by ([`Self::digest`]): of what it
    /// can take, as its last answer says (one from before "Never Use Usage
    /// Credits" can't: carried again for it alone, it would never be in
    /// step).
    fn digest_for(&self, id: &str, mut carried: Carried) -> u64 {
        let legacy = self.state.lock().unwrap().live.get(id).and_then(|l| l.status.as_ref()).is_some_and(|st| st.get("never_credits").is_none());
        if legacy {
            carried.never_credits = None;
        }
        Self::digest(&carried)
    }

    /// What decides whether a host has what is here: the accounts as
    /// they would be carried, without what a renewal changes for the
    /// host that keeps them.
    fn digest(carried: &Carried) -> u64 {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        carried.never_credits.hash(&mut h);
        for a in &carried.accounts {
            (&a.id, &a.name, a.created, a.enabled, &a.kept_on, a.separate).hash(&mut h);
            let c = a.credential.as_ref();
            // (Handed over: its refresh token is the news. Lent: its
            // access token is.)
            c.map(|c| if a.kept_on.as_deref() == Some(carried.you.as_str()) { c.refresh.clone() } else { Some(c.access.clone()) }).hash(&mut h);
        }
        h.finish()
    }

    /// Providers advertised by `host`'s last reported status (None if we
    /// haven't queried its status yet). Legacy v1/v2 hosts that don't include
    /// `"providers"` only support Claude + Codex, so we never hand over or
    /// carry `Antigravity` accounts to them.
    fn advertised_providers(status: &Value) -> Vec<Provider> {
        if let Some(arr) = status["providers"].as_array() {
            let parsed: Vec<Provider> = arr.iter().filter_map(|v| serde_json::from_value::<Provider>(v.clone()).ok()).collect();
            if !parsed.is_empty() {
                return parsed;
            }
        }
        vec![Provider::Claude, Provider::Codex]
    }

    fn known_providers(&self, host: &str) -> Option<Vec<Provider>> {
        let st = self.state.lock().unwrap();
        st.live.get(host).and_then(|l| l.status.as_ref()).map(Self::advertised_providers)
    }

    /// The accounts carried to host `id` now, and how it took them.
    async fn carry(&self, id: &str) -> Result<Carry, String> {
        let target = self.target(id)?;
        let mut supported = match self.known_providers(id) {
            Some(p) => p,
            None => {
                let st = self.ask(&target, &Ask::Status).await?;
                let p = Self::advertised_providers(&st);
                {
                    let mut lock = self.state.lock().unwrap();
                    let live = lock.live.entry(id.to_owned()).or_default();
                    (live.status, live.heard_at) = (Some(st), Some(now()));
                }
                p
            }
        };
        // (A sign-in just taken in, not in the vault yet: nothing carried
        // till it is, the host keeping what it has meanwhile; its save
        // carries again, `Shared::saved_sign_ins`. Astra's review,
        // 2026-11-28, #4: the host gave up the refresh token it kept for a
        // sign-in memory alone had.)
        let Some(carried) = self.shared.carry_to_checked_supported(id, "this computer", &supported).await? else { return Ok(self.deferred(id)) };
        let mut sent = carried.clone();
        let mut status = self.ask(&target, &Ask::Carry { carried }).await?;
        let mut supported_after = Self::advertised_providers(&status);
        self.shared.handed_over(id, &status);
        // If the host gained support for additional providers (e.g., after an
        // upgrade to support Antigravity), immediately carry again with its
        // expanded provider set so newly supported accounts don't stay behind.
        if supported_after.iter().any(|p| !supported.contains(p)) {
            supported = supported_after;
            let Some(carried_again) = self.shared.carry_to_checked_supported(id, "this computer", &supported).await? else { return Ok(self.deferred(id)) };
            sent = carried_again.clone();
            status = self.ask(&target, &Ask::Carry { carried: carried_again }).await?;
            supported_after = Self::advertised_providers(&status);
            self.shared.handed_over(id, &status);
        }
        let unaccepted = self.shared.unaccepted_handovers(id);
        if !unaccepted.is_empty() {
            {
                let mut st = self.state.lock().unwrap();
                let kept = st.kept.entry(id.to_owned()).or_default();
                kept.carried = None;
                let live = st.live.entry(id.to_owned()).or_default();
                (live.status, live.heard_at) = (Some(status), Some(now()));
            }
            self.save();
            return Err(format!("{} did not accept {} handed-over sign-in(s); keeping local refresh tokens until sync succeeds.", self.name(id), unaccepted.len()));
        }
        // The digest of what was sent and taken (a refresh token the host
        // said it keeps gone from here, as `handed_over` has it), never of
        // what's here as the answer came: changed meanwhile (a sign-in's
        // first save), the host is behind still, and carried again (Astra's
        // review, 2026-11-28, #28: it was told in step with a hand-over it
        // never had). Of the providers actually carried (`supported`),
        // never `supported_after`, so any remaining provider mismatch stays
        // behind and retries on the next pass.
        let taken = Self::taken(sent.clone(), &status);
        let digest = Self::digest(&taken);
        let _ = supported_after;
        // (The person's "Never Use Usage Credits" carried to a pool that
        // can't keep to it: said, never told in step; Astra's second
        // review, #22.)
        let unsupported = legacy_credits(sent.never_credits == Some(true), Some(&status), &self.name(id));
        {
            let mut st = self.state.lock().unwrap();
            let kept = st.kept.entry(id.to_owned()).or_default();
            (kept.carried, kept.carried_at, kept.behind_since) = (Some(digest), Some(now()), None);
            let live = st.live.entry(id.to_owned()).or_default();
            (live.status, live.heard_at, live.error, live.retry_in) = (Some(status), Some(now()), None, None);
        }
        self.save();
        Ok(match unsupported {
            Some(why) => Carry::Unsupported(why),
            None => Carry::Done,
        })
    }

    /// Nothing carried to host `id` yet ([`Carry::Deferred`]): behind
    /// since now, until the carry its cause makes (the vault's opening, a
    /// sign-in's first save), never said in step meanwhile.
    fn deferred(&self, id: &str) -> Carry {
        self.state.lock().unwrap().kept.entry(id.to_owned()).or_default().behind_since.get_or_insert(now());
        self.save();
        Carry::Deferred
    }

    /// The hosts whose pools don't have what is here.
    fn behind(&self) -> Vec<String> {
        // (The vault not open: nothing known here to carry yet.)
        if !self.shared.is_open() {
            return Vec::new();
        }
        let ids: Vec<String> = self.state.lock().unwrap().kept.iter().filter(|(_, k)| k.wanted).map(|(id, _)| id.clone()).collect();
        ids.into_iter()
            .filter(|id| {
                let st = self.state.lock().unwrap();
                st.known.iter().any(|(known, _, _)| known == id) && st.live.get(id).is_none_or(|l| l.doing.is_none())
            })
            .filter(|id| {
                // (Asked without marking anything: what would be carried, were it.
                // A host not heard from yet is taken to have what the pool
                // serves.)
                let supported = self.known_providers(id).unwrap_or_else(|| Provider::SERVED.to_vec());
                let now_is = self.digest_for(id, self.shared.would_carry_supported(id, "this computer", &supported));
                self.stale(id) || !self.shared.unaccepted_handovers(id).is_empty() || self.state.lock().unwrap().kept.get(id).is_some_and(|k| k.carried != Some(now_is))
            })
            .collect()
    }

    /// The pool on host `id` runs another program than the one this
    /// Olo carries: Olo was upgraded since it was put there. (Not where
    /// Olo carries none, nor for a host it has none for.)
    fn stale(&self, id: &str) -> bool {
        self.stale_in(&self.state.lock().unwrap(), id)
    }

    /// [`Self::stale`], the state locked already.
    fn stale_in(&self, st: &State, id: &str) -> bool {
        self.builds.iter().any(|b| !b.bytes.is_empty())
            && st.kept.get(id).is_some_and(|k| k.wanted && k.build.as_deref() != Some(self.build_id.as_str()))
            && st.live.get(id).is_none_or(|l| !l.hopeless)
    }

    /// The accounts changed (or a host came to be known): every pool
    /// that doesn't have them is carried them, a moment after.
    pub fn carry_soon(self: &Arc<Self>) {
        if self.shared.drain.retired() {
            return;
        }
        let hosts = self.clone();
        self.shared.spawn(async move {
            tokio::time::sleep(Duration::from_secs(2)).await;
            if hosts.shared.drain.retired() {
                return;
            }
            // (One being done something now is looked at again when that
            // ends, `Live::pending`.)
            {
                let mut st = hosts.state.lock().unwrap();
                for live in st.live.values_mut().filter(|l| l.doing.is_some()) {
                    live.pending = true;
                }
            }
            for id in hosts.behind() {
                if hosts.shared.drain.retired() {
                    break;
                }
                hosts.clone().carry_and_say(id, false).await;
            }
        });
    }

    /// Carried, and said: in step, or behind and why, to be tried again
    /// by itself (a minute, then two, up to ten) for as long as it is.
    /// Where the host's program isn't this Olo's (an upgrade of Olo),
    /// that is put there first: an upgrade reaches the hosts by itself.
    async fn carry_and_say(self: Arc<Self>, id: String, asked: bool) {
        let Some((stale, op)) = self.carrying(&id) else { return };
        self.carried_and_said(id, asked, stale, op).await;
    }

    /// Host `id` marked as being carried to (or upgraded first, where its
    /// program is another Olo's: true), at once, as it's asked, with the
    /// number of this doing; None where it's being done something already,
    /// or this copy handed over. Looked at and marked under one lock: of
    /// two asking at once (a retry and Sync All), one does it (Astra's and
    /// Neon's reviews, 2026-11-28: both did, and the first to end said the
    /// second's done).
    fn carrying(&self, id: &str) -> Option<(bool, u64)> {
        if self.shared.drain.retired() {
            return None;
        }
        let begun = {
            let mut st = self.state.lock().unwrap();
            let stale = self.stale_in(&st, id);
            Self::begin(&mut st, id, if stale { "Upgrading" } else { "Syncing" }).map(|op| (stale, op))
        };
        if begun.is_some() {
            self.told();
        }
        begun
    }

    /// `doing` begun on host `id`, under the lock: its number, None where
    /// something is being done there already.
    fn begin(st: &mut State, id: &str, doing: &str) -> Option<u64> {
        if st.live.get(id).is_some_and(|l| l.doing.is_some()) {
            return None;
        }
        st.ops += 1;
        let op = st.ops;
        let live = st.live.entry(id.to_owned()).or_default();
        (live.doing, live.op) = (Some(doing.to_owned()), op);
        Some(op)
    }

    /// What was begun on host `id` as `op` ended: `doing` let go, and how
    /// it went set, unless something else is being done there now.
    ///
    /// Whether something changed here while it was under way (its
    /// `pending`, taken with the end under the same lock: never a change
    /// set between the two and lost; Astra's and Neon's third reviews,
    /// 2026-11-29, #27 and #11).
    fn ended(st: &mut State, id: &str, op: u64, error: Option<String>) -> bool {
        let live = st.live.entry(id.to_owned()).or_default();
        if live.op == op {
            (live.doing, live.error) = (None, error);
            std::mem::take(&mut live.pending)
        } else {
            false
        }
    }

    /// [`Self::carry_and_say`], `id` marked as being carried to already
    /// ([`Self::carrying`]), as `op`.
    async fn carried_and_said(self: Arc<Self>, id: String, asked: bool, stale: bool, op: u64) {
        let doing = Doing { hosts: self.clone(), id: id.clone(), op, ended: false };
        let put = if stale { self.put(&id, false).await } else { Ok(()) };
        let done = match put {
            Ok(()) => self.carry(&id).await,
            Err(why) => Err(why),
        };
        let (error, again) = {
            let mut st = self.state.lock().unwrap();
            let (error, again) = match done {
                Ok(Carry::Done | Carry::Deferred) => (None, None),
                // (Carried, but not all of it kept to there: said as its
                // error, and not tried again by itself.)
                Ok(Carry::Unsupported(why)) => (Some(why), None),
                Err(why) => {
                    let kept = st.kept.entry(id.clone()).or_default();
                    kept.behind_since.get_or_insert(now());
                    let live = st.live.entry(id.clone()).or_default();
                    // (Asked by the person: from the start again.)
                    let wait = if asked { 60 } else { live.retry_in.map_or(60, |w| (w * 2).min(600)) };
                    live.retry_in = Some(wait);
                    (Some(why), Some(wait))
                }
            };
            (error, again)
        };
        let pending = doing.end(error);
        self.save();
        self.told();
        if let Some(wait) = again {
            let hosts = self.clone();
            self.shared.spawn(async move {
                tokio::time::sleep(Duration::from_secs(wait)).await;
                if !hosts.shared.drain.retired() && hosts.behind().contains(&id) {
                    Box::pin(hosts.clone().carry_and_say(id, false)).await;
                }
            });
        } else if pending {
            // (What changed while this was under way: carried too, `Live::
            // pending`.)
            self.carry_soon();
        }
    }

    /// The host's program put there and its service started (or
    /// started again, with the program the app carries now), then the
    /// accounts carried.
    async fn install(&self, id: &str) -> Result<(), String> {
        self.put(id, true).await?;
        self.state.lock().unwrap().kept.entry(id.to_owned()).or_default().wanted = true;
        self.save();
        match self.carry(id).await? {
            Carry::Unsupported(why) => Err(why),
            Carry::Done | Carry::Deferred => Ok(()),
        }
    }

    /// The program this Olo carries put on host `id` and its service
    /// started with it. `asked`: by the person (Install: the service
    /// is started anew whatever is there); else by itself, after an
    /// upgrade of Olo, and where that very program is there already,
    /// in its place and answering, nothing is touched.
    async fn put(&self, id: &str, asked: bool) -> Result<(), String> {
        let target = self.target(id)?;
        let name = format!("olo-pool-host-{}", self.build_id);
        let (_, said) = self
            .run(&target, &format!("sh -c {}", word(&format!("uname -sm; [ -x \"$HOME\"/{DIR}/{name} ] && \"$HOME\"/{DIR}/{name} --version; readlink \"$HOME\"/{DIR}/olo-pool-host"))), None)
            .await?;
        let mut lines = said.lines();
        let uname = lines.next().unwrap_or_default().to_owned();
        let rest: Vec<&str> = lines.map(str::trim).collect();
        let there = rest.contains(&format!("olo-pool-host {}", crate::host::VERSION).as_str());
        if !asked && there && rest.contains(&name.as_str()) && self.ask(&target, &Ask::Status).await.is_ok() {
            return self.put_there(id);
        }
        if !there {
            let mut kind = uname.split_whitespace();
            let (system, machine) = (kind.next().unwrap_or_default(), kind.next().unwrap_or_default());
            let build = self.builds.iter().find(|b| system == "Linux" && b.machines.contains(&machine) && !b.bytes.is_empty());
            let Some(build) = build else {
                self.live(id, |l| l.hopeless = true);
                return Err(format!("Olo has no Token Pool for {}.", if uname.is_empty() { "that host" } else { &uname }));
            };
            // (Whole, able to run there, and in its place in one move.)
            let takes = format!(
                "set -e; d=\"$HOME\"/{DIR}; mkdir -p \"$d\"; chmod 700 \"$d\"; t=\"$d/.new.$$\"; trap 'rm -f \"$t\"' EXIT; cat > \"$t\"; \
                 if [ \"$(wc -c < \"$t\" | tr -d ' ')\" != {len} ]; then echo 'it came short'; exit 3; fi; chmod 755 \"$t\"; \
                 if ! \"$t\" --version > /dev/null 2>&1; then echo 'it does not run here'; exit 4; fi; mv -f \"$t\" \"$d/{name}\"; \
                 find \"$d\" -type f -name 'olo-pool-host-*' ! -name {name} -exec rm -f {{}} + 2> /dev/null || true",
                len = build.bytes.len()
            );
            let (ok, said) = self.run(&target, &format!("sh -c {}", word(&takes)), Some(build.bytes)).await?;
            if !ok {
                return Err(format!("The Token Pool couldn’t be put there: {}", last(&said)));
            }
        }
        let service = service_script(&name);
        let (ok, said) = self.run(&target, &format!("sh -c {}", word(&service)), None).await?;
        if !ok {
            return Err(format!("The Token Pool’s service couldn’t be started there: {}", last(&said)));
        }
        self.put_there(id)
    }

    /// Host `id` has this Olo's program: kept, so it isn't put again.
    fn put_there(&self, id: &str) -> Result<(), String> {
        {
            let mut st = self.state.lock().unwrap();
            st.kept.entry(id.to_owned()).or_default().build = Some(self.build_id.clone());
            // Clear cached provider capabilities so the following `carry()`
            // queries fresh `Ask::Status` from the newly upgraded binary.
            st.live.entry(id.to_owned()).or_default().status = None;
        }
        self.save();
        Ok(())
    }

    /// The host's pool taken away: every sign-in it keeps given back
    /// first (none is lost with it: where one can't be, nothing is
    /// removed), then its service, the clients there as they were, its
    /// files and its program. `for_host`: the host its account moves to
    /// (Rex's move), what it kept kept here for that host alone till it has
    /// a pool of its own.
    async fn remove(&self, id: &str, for_host: Option<&str>) -> Result<(), String> {
        let target = self.target(id)?;
        // (Not before the vault is open: which sign-ins the host keeps for
        // this pool isn't known till then, and none would be taken back;
        // Astra's second review, 2026-11-28, #1.)
        if !self.shared.is_open() {
            return Err("Token Pool’s accounts aren’t open yet (is the keyring locked?), so the sign-ins kept there can’t be taken back. Nothing was removed.".into());
        }
        for (account, login) in self.shared.kept_on_as(id) {
            let answer = self
                .ask(&target, &Ask::GiveBack { id: account.clone(), to: "this computer".into(), login: Some(login) })
                .await
                .map_err(|why| format!("A sign-in kept there couldn’t be taken back ({why}). Nothing was removed."))?;
            let credential: Credential = serde_json::from_value(answer["credential"].clone()).map_err(|_| "A sign-in kept there couldn’t be taken back. Nothing was removed.".to_owned())?;
            // (Taken back only as the sign-in it was asked for, and kept
            // in the vault here before the host's copy goes: #18, #2.)
            // (The number of the one it gave back, as it says: Astra's third
            // review, 2026-11-29, #3.)
            let theirs = answer["login"].as_i64();
            self.shared
                .took_back_from(id, &account, login, theirs, credential, for_host)
                .map_err(|why| format!("A sign-in taken back from there couldn’t be kept here ({why}). Nothing was removed."))?;
        }
        let gone = format!(
            "d=\"$HOME\"/{DIR}; export XDG_RUNTIME_DIR=\"${{XDG_RUNTIME_DIR:-/run/user/$(id -u)}}\"; \
             if command -v systemctl > /dev/null 2>&1; then systemctl --user disable --now {UNIT} > /dev/null 2>&1 || true; rm -f \"${{XDG_CONFIG_HOME:-$HOME/.config}}/systemd/user/{UNIT}\"; systemctl --user daemon-reload > /dev/null 2>&1 || true; fi; \
             echo '{{\"do\":\"stop\"}}' | \"$d/olo-pool-host\" ctl > /dev/null 2>&1 || true; \
             \"$d/olo-pool-host\" put-back 2>&1 || true; \"$d/olo-pool-host\" forget 2>&1 || true; rm -rf \"$d\"; echo removed"
        );
        let (ok, said) = self.run(&target, &format!("sh -c {}", word(&gone)), None).await?;
        if !ok {
            return Err(format!("It couldn’t be removed: {}", last(&said)));
        }
        {
            let mut st = self.state.lock().unwrap();
            st.kept.remove(id);
            st.live.remove(id);
        }
        self.save();
        Ok(())
    }

    /// How the host's pool stands now, asked of it.
    async fn look(&self, id: &str) -> Result<(), String> {
        let target = self.target(id)?;
        let status = self.ask(&target, &Ask::Status).await?;
        // (What it can't keep to still said, never cleared by a look: #26.)
        let unsupported = legacy_credits(self.shared.never_credits(), Some(&status), &self.name(id));
        self.live(id, |l| (l.status, l.heard_at, l.error) = (Some(status), Some(now()), unsupported));
        Ok(())
    }

    /// Every host that has a pool and nothing being done to it is asked
    /// how its pool stands, quietly (no "Asking…": for a window that
    /// shows them, now and then while it is open).
    pub fn refresh(self: &Arc<Self>) {
        let ids: Vec<String> = {
            let st = self.state.lock().unwrap();
            st.kept.iter().filter(|(id, k)| k.wanted && st.known.iter().any(|(known, _, _)| known == *id) && st.live.get(*id).is_none_or(|l| l.doing.is_none())).map(|(id, _)| id.clone()).collect()
        };
        for id in ids {
            let hosts = self.clone();
            self.shared.spawn(async move {
                if let Err(why) = hosts.look(&id).await {
                    hosts.live(&id, |l| l.error = Some(why));
                }
            });
        }
    }

    /// Does `what` to host `id` ("install", "remove", "sync", "look"),
    /// on the gateway's threads: how it goes shows in [`Self::list`].
    pub fn act(self: &Arc<Self>, id: &str, what: &str) -> Result<(), String> {
        self.target(id)?;
        // (`move-to-DEST`: removed for an account moving to host DEST, what
        // it keeps kept for that host.)
        let moving_to = what.strip_prefix("move-to-").map(str::to_owned);
        if let Some(dest) = &moving_to {
            self.target(dest)?;
        }
        let doing = match what {
            "install" => "Installing",
            "remove" => "Removing",
            "sync" => "Syncing",
            "look" => "Asking",
            _ if moving_to.is_some() => "Removing",
            _ => return Err(format!("There is no “{what}” for a host’s pool.")),
        };
        // (Marked as it's asked, before this answers: what asked, Sync All,
        // sees it under way at once, and its end when it ends; Ben's,
        // 2026-11-28: "Syncing 1 remote host…" never went. And let go
        // again where there's nothing to do it: the gateway's runtime not
        // running, Astra's review, #33.)
        // (Said with the name read from the state as it's held, never
        // asked of it again under its own lock; Astra's second review, #19.)
        let busy = |st: &State| format!("Something is being done to {} already.", Self::name_in(st, id));
        if what == "sync" {
            let Some((stale, op)) = self.carrying(id) else { return Err(busy(&self.state.lock().unwrap())) };
            let (hosts, host) = (self.clone(), id.to_owned());
            if !self.shared.spawn(async move { hosts.carried_and_said(host, true, stale, op).await }) {
                return Err(self.not_running(id, op));
            }
            return Ok(());
        }
        let op = {
            let mut st = self.state.lock().unwrap();
            let Some(op) = Self::begin(&mut st, id, doing) else { return Err(busy(&st)) };
            let live = st.live.entry(id.to_owned()).or_default();
            (live.error, live.hopeless) = (None, false);
            op
        };
        self.told();
        let (hosts, host, what) = (self.clone(), id.to_owned(), what.to_owned());
        let spawned = self.shared.spawn(async move {
            let id = host;
            let doing = Doing { hosts: hosts.clone(), id: id.clone(), op, ended: false };
            let done = match what.as_str() {
                "install" => {
                    // (What was kept here for a host that has no pool now,
                    // a move given up, anyone's again: this one's.)
                    let kept: Vec<String> = hosts.state.lock().unwrap().kept.iter().filter(|(_, k)| k.wanted).map(|(h, _)| h.clone()).collect();
                    hosts.shared.release_kept_for(&|h| h == id || kept.iter().any(|k| k == h));
                    hosts.install(&id).await
                }
                "remove" => hosts.remove(&id, None).await,
                w if w.starts_with("move-to-") => hosts.remove(&id, w.strip_prefix("move-to-")).await,
                _ => hosts.look(&id).await,
            };
            // (What changed while it was under way, a look or an install:
            // carried now; #27, #11.)
            let pending = doing.end(done.err());
            hosts.told();
            if pending {
                hosts.carry_soon();
            }
        });
        if !spawned {
            return Err(self.not_running(id, op));
        }
        Ok(())
    }
}

/// Distinguish SSH failures that happened BEFORE stdin could be delivered to
/// `olo-pool-host ctl` (`Unreachable`: connect refused, auth refused, unknown
/// host key, exec setup failed) from failures AFTER delivery started
/// (`Unclear`: timeout, write/EOF drop mid-command).
pub(crate) fn classify_ssh_redeem_error(e: olo_rex_client::RexError) -> Claimed {
    use olo_rex_client::RexError;
    match &e {
        RexError::SshRefused(_) | RexError::SshHostUnknown(_) | RexError::Io(_) => Claimed::Unreachable(said(e)),
        RexError::Ssh(msg) if !msg.starts_with("sending to ") => Claimed::Unreachable(said(e)),
        _ => Claimed::Unclear(said(e)),
    }
}

/// Parse the JSON line returned by `olo-pool-host ctl` for `Ask::Redeem`.
/// Unknown or missing error `kind`, malformed JSON, or missing outcome fields
/// are always treated as [`Claimed::Unclear`] so the borrower reconciles by
/// `op_id` rather than risking a second spend.
pub(crate) fn parse_redeem_reply(last: &str) -> Result<RemoteClaim, Claimed> {
    let answer: Value = serde_json::from_str(last).map_err(|_| Claimed::Unclear("The Token Pool there answered something else.".to_owned()))?;
    if let Some(why) = answer["error"].as_str() {
        if why.starts_with("not understood") {
            return Err(Claimed::Unsupported(why.to_owned()));
        }
        return Err(match answer["kind"].as_str() {
            Some("refused") => Claimed::Refused(why.to_owned()),
            Some("not_now") => Claimed::NotNow(why.to_owned()),
            Some("no_record") => Claimed::NoRecord(why.to_owned()),
            Some("unreachable") => Claimed::Unreachable(why.to_owned()),
            // `"unclear"` or any unknown/missing `kind`: assume ambiguous!
            _ => Claimed::Unclear(why.to_owned()),
        });
    }
    serde_json::from_value::<RemoteClaim>(answer).map_err(|_| Claimed::Unclear("The Token Pool there answered without a valid reset outcome.".to_owned()))
}

impl Hosting for Hosts {
    fn list(&self) -> Value {
        json!({ "hosts": Hosts::list(self) })
    }

    fn act(self: Arc<Self>, id: &str, what: &str) -> Result<(), String> {
        Hosts::act(&self, id, what)
    }
}

/// Why a host couldn't be reached, as the windows say it. A host this
/// computer has never met: the pool signs in with nobody to ask, so it
/// never takes a key on trust; Rex asks, once, and after that the pool
/// knows it too.
fn said(e: olo_rex_client::RexError) -> String {
    match e {
        olo_rex_client::RexError::SshHostUnknown(_) => "This computer hasn’t met that host yet. Connect to it in Olo Rex Client first.".to_owned(),
        e => e.to_string(),
    }
}

fn word(s: &str) -> String {
    olo_rex_client::provision::shell_word(s)
}

fn last(said: &str) -> String {
    said.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("the host said nothing").trim().to_owned()
}

/// The host's script that puts program `name` in its place and its service
/// to work: the account's own unit where it has systemd (kept running while
/// it is signed out, where the host lets it), else started now and again by
/// Olo when found stopped. The program running there is asked first to hand
/// over to the new one (`olo-pool-host`'s `upgrade`): nothing under way is
/// cut, and the service isn't restarted; one from before (or none) is stopped
/// and the service restarted, as it was.
pub(crate) fn service_script(name: &str) -> String {
    format!(
        "set -e; d=\"$HOME\"/{DIR}; ln -sfn {name} \"$d/olo-pool-host\"; \
             up=0; out=$(echo '{{\"do\":\"upgrade\"}}' | \"$d/olo-pool-host\" ctl 2> /dev/null || true); \
             if echo \"$out\" | grep -q '\"upgrading\"'; then up=1; \
             elif echo \"$out\" | grep -q '\"deferred\"'; then echo 'reset claim in progress; upgrade deferred'; exit 6; \
             else echo '{{\"do\":\"stop\"}}' | \"$d/olo-pool-host\" ctl > /dev/null 2>&1 || true; fi; \
             export XDG_RUNTIME_DIR=\"${{XDG_RUNTIME_DIR:-/run/user/$(id -u)}}\"; \
             if command -v systemctl > /dev/null 2>&1 && systemctl --user show-environment > /dev/null 2>&1; then \
               u=\"${{XDG_CONFIG_HOME:-$HOME/.config}}/systemd/user\"; mkdir -p \"$u\"; \
               printf '[Unit]\\nDescription=Olo Token Pool\\n\\n[Service]\\nExecStart=%s/olo-pool-host serve\\nRestart=on-failure\\nRestartSec=5\\n\\n[Install]\\nWantedBy=default.target\\n' \"$d\" > \"$u/{UNIT}\"; \
               systemctl --user daemon-reload; systemctl --user enable {UNIT} > /dev/null 2>&1 || true; [ $up = 1 ] || systemctl --user restart {UNIT}; \
               loginctl enable-linger \"$(id -un)\" > /dev/null 2>&1 || true; \
             elif [ $up = 0 ]; then (setsid nohup \"$d/olo-pool-host\" serve > /dev/null 2>&1 &); fi; \
             i=0; while [ $i -lt 40 ]; do if echo '{{\"do\":\"status\"}}' | \"$d/olo-pool-host\" ctl > /dev/null 2>&1; then echo running; exit 0; fi; i=$((i + 1)); sleep 0.25; done; \
             echo 'it did not start'; exit 5"
    )
}

/// A host's answer with Antigravity taken out of it, whole: an older host
/// still serves it, and nothing of it may be cached, aggregated, printed
/// or forwarded here. Its `providers` lose it, its `accounts`, `open` and
/// `served` rows of it go, and its `sign_ins` keep only the accounts that
/// survive (Rex counts the raw `accounts` array). Any other answer is
/// returned as it came.
fn normalised(mut v: Value) -> Value {
    let has = ["providers", "accounts", "open", "served", "sign_ins"].iter().any(|k| v.get(*k).is_some());
    if !has {
        return v;
    }
    let served = |row: &Value| row.get("provider").and_then(|p| serde_json::from_value::<Provider>(p.clone()).ok()).is_none_or(|p| p.is_served());
    for key in ["accounts", "open", "served"] {
        if let Some(arr) = v.get_mut(key).and_then(Value::as_array_mut) {
            arr.retain(served);
        }
    }
    if let Some(arr) = v.get_mut("providers").and_then(Value::as_array_mut) {
        arr.retain(|p| serde_json::from_value::<Provider>(p.clone()).is_ok_and(|p| p.is_served()));
    }
    if let Some(ids) = v.get("accounts").and_then(Value::as_array).map(|a| a.iter().filter_map(|r| r.get("id").and_then(Value::as_str).map(str::to_owned)).collect::<Vec<_>>())
        && let Some(arr) = v.get_mut("sign_ins").and_then(Value::as_array_mut)
    {
        arr.retain(|s| s.get("id").and_then(Value::as_str).is_some_and(|id| ids.iter().any(|k| k == id)));
    }
    v
}

#[cfg(test)]
mod service_tests {
    use super::*;

    /// A sync asked for is under way as it's asked (what asked, Sync All,
    /// sees it at once) and over when it's done, here with the error its
    /// row says (no host answers there), each told as it changes.
    #[test]
    fn a_sync_is_under_way_as_its_asked_and_over_when_done() {
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let tx = Mutex::new(tx);
        let shared = Shared::new(crate::store::Saved::default(), None, crate::upstream::Upstreams::fake("http://127.0.0.1:9"), || {});
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
        shared.set_runtime(runtime.handle().clone());
        let hosts = Hosts::demo(shared, move || {
            let _ = tx.lock().unwrap().send(());
        });
        // (A host that takes one connection and holds it till the test
        // lets it go, then hangs up and listens no more: the sync is under
        // way until then, whatever the machine's speed, and fails then; no
        // thread of the test's left after it. Astra's review, #38.)
        let hangs_up = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = hangs_up.local_addr().unwrap().port();
        let (let_go, gate) = std::sync::mpsc::channel::<()>();
        let host = std::thread::spawn(move || {
            if let Ok((c, _)) = hangs_up.accept() {
                let _ = gate.recv_timeout(Duration::from_secs(30));
                drop(c);
            }
        });
        hosts.set_known(vec![("dev".into(), "dev".into(), format!("ssh://nobody@127.0.0.1:{port}"))]);
        Hosts::act(&hosts, "dev", "sync").unwrap();
        let now = |hosts: &Arc<Hosts>| hosts.list().into_iter().find(|h| h.id == "dev").unwrap();
        assert_eq!(now(&hosts).doing.as_deref(), Some("Syncing"), "not under way as it was asked");
        assert!(Hosts::act(&hosts, "dev", "sync").is_err(), "asked twice at once");
        let _ = let_go.send(());
        // (Its listener stopped however far the test got: a connection of
        // its own wakes one still waiting to accept, never left to block the
        // join; Astra's second review, #48.)
        let _ = std::net::TcpStream::connect(("127.0.0.1", port));
        host.join().unwrap();
        let started = std::time::Instant::now();
        while now(&hosts).doing.is_some() {
            assert!(started.elapsed() < Duration::from_secs(30), "the sync never ended");
            let _ = rx.recv_timeout(Duration::from_secs(1));
        }
        assert!(now(&hosts).error.is_some(), "its end wasn't said");
    }

    /// Asked to do something else to a host while it's being synced, the
    /// answer comes at once: busy, never a wait on itself (Astra's second
    /// review, 2026-11-28, #19: the busy error read the host's name under
    /// the lock it held, and the window's looper froze).
    #[test]
    fn another_doing_while_a_sync_is_under_way_is_turned_away_at_once() {
        let shared = Shared::new(crate::store::Saved::default(), None, crate::upstream::Upstreams::fake("http://127.0.0.1:9"), || {});
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
        shared.set_runtime(runtime.handle().clone());
        let hosts = Hosts::demo(shared, || {});
        let hangs_up = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = hangs_up.local_addr().unwrap().port();
        let (let_go, gate) = std::sync::mpsc::channel::<()>();
        let host = std::thread::spawn(move || {
            if let Ok((c, _)) = hangs_up.accept() {
                let _ = gate.recv_timeout(Duration::from_secs(30));
                drop(c);
            }
        });
        hosts.set_known(vec![("dev".into(), "dev".into(), format!("ssh://nobody@127.0.0.1:{port}"))]);
        Hosts::act(&hosts, "dev", "sync").unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let h = hosts.clone();
        std::thread::spawn(move || {
            let _ = tx.send(Hosts::act(&h, "dev", "look"));
        });
        let answer = rx.recv_timeout(Duration::from_secs(10));
        if answer.is_err() {
            // (Waiting on itself: what holds the lock never lets it go,
            // and the runtime can't be dropped.)
            std::mem::forget(runtime);
            panic!("asked while a sync was under way, it never answered");
        }
        assert!(answer.unwrap().unwrap_err().contains("already"));
        let _ = let_go.send(());
        let _ = std::net::TcpStream::connect(("127.0.0.1", port));
        host.join().unwrap();
    }

    /// The vault not open yet, a host's pool is never removed: which
    /// sign-ins it keeps for this pool isn't known, and none would be taken
    /// back first (Astra's second review, 2026-11-28, #1).
    #[test]
    fn a_hosts_pool_isnt_removed_while_the_vault_is_shut() {
        let shared = Shared::new(crate::store::Saved::default(), None, crate::upstream::Upstreams::fake("http://127.0.0.1:9"), || {});
        shared.pool.lock().unwrap().loaded = false;
        let hosts = Hosts::demo(shared, || {});
        hosts.set_known(vec![("dev".into(), "dev".into(), "ssh://nobody@127.0.0.1:9".into())]);
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let e = rt.block_on(hosts.remove("dev", None)).unwrap_err();
        assert!(e.contains("Nothing was removed"), "{e}");
    }

    /// What's begun on a host is ended by what it began alone: an end of
    /// an earlier doing never says another's done (Astra's review, #33),
    /// and one asked for with nothing to run it (the gateway's runtime not
    /// running) is let go at once, never left under way for good.
    #[test]
    fn a_doing_is_ended_by_itself_alone() {
        let mut st = State::default();
        let first = Hosts::begin(&mut st, "dev", "Syncing").unwrap();
        assert!(Hosts::begin(&mut st, "dev", "Installing").is_none(), "two at once");
        Hosts::ended(&mut st, "dev", first, None);
        let second = Hosts::begin(&mut st, "dev", "Installing").unwrap();
        Hosts::ended(&mut st, "dev", first, Some("late".into()));
        assert_eq!(st.live["dev"].doing.as_deref(), Some("Installing"), "an earlier doing's end ended another");
        Hosts::ended(&mut st, "dev", second, None);
        assert!(st.live["dev"].doing.is_none());
        // No runtime: refused, and nothing left under way.
        let shared = Shared::new(crate::store::Saved::default(), None, crate::upstream::Upstreams::fake("http://127.0.0.1:9"), || {});
        let hosts = Hosts::demo(shared, || {});
        hosts.set_known(vec![("dev".into(), "dev".into(), "ssh://nobody@127.0.0.1:9".into())]);
        assert!(Hosts::act(&hosts, "dev", "sync").is_err(), "a sync with nothing to run it said begun");
        assert!(hosts.list().iter().all(|h| h.doing.is_none()), "left under way for good");
    }

    /// What changed here while something was done to a host (a look, an
    /// install) is carried once it ends: its end takes the change with it,
    /// under the same lock, never left for good; an earlier doing's end
    /// takes nothing of another's (Astra's and Neon's third reviews,
    /// 2026-11-29, #27 and #11).
    #[test]
    fn what_changed_while_a_host_was_busy_is_carried_once_it_ends() {
        let mut st = State::default();
        let looking = Hosts::begin(&mut st, "dev", "Looking").unwrap();
        st.live.get_mut("dev").unwrap().pending = true;
        assert!(Hosts::ended(&mut st, "dev", looking, None), "what changed meanwhile not carried");
        assert!(!st.live["dev"].pending);
        let installing = Hosts::begin(&mut st, "dev", "Installing").unwrap();
        st.live.get_mut("dev").unwrap().pending = true;
        assert!(!Hosts::ended(&mut st, "dev", looking, None), "an earlier doing's end took another's change");
        assert!(Hosts::ended(&mut st, "dev", installing, None));
    }

    /// What a host is said to have is what it was sent and took: a refresh
    /// token it said it keeps gone from here, as `handed_over` has it, never
    /// what's here as its answer came (Astra's review, #28).
    #[test]
    fn a_host_has_what_it_was_sent_and_took() {
        let mut a = crate::model::Account::new("a1".into(), "Work".into(), crate::model::Provider::Claude);
        a.email = Some("pat@example.com".into());
        let cred = crate::model::Credential { access: "t".into(), refresh: Some("r".into()), expires_at: None, account_id: None };
        let sent = Carried {
            from: "this computer".into(),
            you: "build".into(),
            accounts: vec![crate::gateway::CarriedAccount {
                id: "a1".into(),
                name: "Work".into(),
                provider: a.provider,
                created: 1,
                enabled: true,
                email: a.email.clone(),
                plan: None,
                org: None,
                separate: false,
                kept_on: Some("build".into()),
                credential: Some(cred.clone()),
                login: 0,
            }],
            host_claims: true,
            covered_providers: None,
            never_credits: Some(false),
        };
        let took = Hosts::taken(sent.clone(), &serde_json::json!({"sign_ins": [{"id": "a1", "kept": true, "login": 0}], "never_credits": false}));
        assert!(took.accounts[0].credential.as_ref().is_some_and(|c| c.refresh.is_none()), "the refresh token kept there still counted here");
        // What it would be sent now, the hand-over done: the same.
        let mut now = sent.clone();
        now.accounts[0].credential.as_mut().unwrap().refresh = None;
        assert_eq!(Hosts::digest(&took), Hosts::digest(&now));
        // Not taken: what was sent.
        assert_eq!(Hosts::digest(&Hosts::taken(sent.clone(), &serde_json::json!({"never_credits": false}))), Hosts::digest(&sent));
        // Taken by a host from before "Never Use Usage Credits", which says
        // nothing of it: never counted as taken (Astra's second review,
        // #22).
        let legacy = Hosts::taken(sent.clone(), &serde_json::json!({"sign_ins": [{"id": "a1", "kept": true}]}));
        assert_eq!(legacy.never_credits, None, "a legacy host told in step with a setting it ignored");
        // Kept there as another sign-in than the one here (its number): the
        // refresh token here still counted, never given up for it (#4).
        let other = Hosts::taken(sent.clone(), &serde_json::json!({"sign_ins": [{"id": "a1", "kept": true, "login": 5}], "never_credits": false}));
        assert!(other.accounts[0].credential.as_ref().is_some_and(|c| c.refresh.is_some()), "given up for a sign-in the host kept that isn't this one");
        // The preference changed meanwhile: behind.
        let mut changed = now.clone();
        changed.never_credits = Some(true);
        assert_ne!(Hosts::digest(&took), Hosts::digest(&changed));
    }

    /// A host whose pool is from before "Never Use Usage Credits", which
    /// is on here, is said to need updating, whole, by one rule (the
    /// setting here, and what its pool says it can do) whatever was last
    /// done there: never in step, nor cleared by a look at it (Astra's and
    /// Neon's third reviews, 2026-11-29, #26 and #5).
    #[test]
    fn a_legacy_hosts_warning_stands_until_its_installed_again() {
        let legacy = serde_json::json!({"accounts": [], "sign_ins": []});
        assert!(legacy_credits(true, Some(&legacy), "build").is_some());
        assert!(legacy_credits(true, Some(&serde_json::json!({"never_credits": true})), "build").is_none());
        assert!(legacy_credits(false, Some(&legacy), "build").is_none());
        assert!(legacy_credits(true, None, "build").is_none(), "said of a host never heard from");
        let shared = Shared::new(crate::store::Saved::default(), None, crate::upstream::Upstreams::fake("http://127.0.0.1:9"), || {});
        shared.set_never_credits(true);
        let hosts = Hosts::demo(shared, || {});
        hosts.set_known(vec![("dev".into(), "dev".into(), "ssh://nobody@127.0.0.1:9".into())]);
        {
            // (In step as far as its carry went, and looked at since: its
            // error cleared, its answer the legacy pool's.)
            let mut st = hosts.state.lock().unwrap();
            let kept = st.kept.entry("dev".into()).or_default();
            (kept.wanted, kept.carried, kept.carried_at) = (true, Some(1), Some(now()));
            let live = st.live.entry("dev".into()).or_default();
            (live.status, live.error) = (Some(legacy), None);
        }
        let h = hosts.list().into_iter().find(|h| h.id == "dev").unwrap();
        assert!(h.unsupported && !h.in_step, "in step with a setting it ignores");
        assert!(h.error.as_deref().is_some_and(|e| e.contains("older than this Olo") && e.contains("Install it again")), "{:?}", h.error);
    }

    /// The program there is asked to hand over before anything is stopped,
    /// aborts without stopping when a claim defers upgrade, and restarts the
    /// service only where handover couldn't run (one from before `upgrade`,
    /// or none running).
    #[test]
    fn the_service_is_handed_over_before_it_is_stopped() {
        let s = service_script("olo-pool-host-abc");
        let (upgrade, deferred, stop, restart) =
            (s.find(r#"{"do":"upgrade"}"#).unwrap(), s.find(r#""deferred""#).unwrap(), s.find(r#"{"do":"stop"}"#).unwrap(), s.find("systemctl --user restart").unwrap());
        assert!(upgrade < deferred && deferred < stop && stop < restart, "{s}");
        assert!(s.contains("[ $up = 1 ] || systemctl --user restart") && s.contains("elif [ $up = 0 ]; then (setsid nohup"), "{s}");
        assert!(s.contains("ln -sfn olo-pool-host-abc"), "{s}");
    }

    #[test]
    fn redeem_wire_replies_classify_legacy_definitive_and_unclear() {
        assert!(matches!(
            parse_redeem_reply(r#"{"outcome":"redeemed","redeemed":true,"account":"a","credit_id":"g1","cleared_shared":true}"#),
            Ok(RemoteClaim::Redeemed { ref account, ref credit_id, cleared_shared: true, .. }) if account == "a" && credit_id == "g1"
        ));
        assert!(matches!(
            parse_redeem_reply(r#"{"outcome":"already_ready","redeemed":false,"account":"b"}"#),
            Ok(RemoteClaim::AlreadyReady { ref account, .. }) if account == "b"
        ));
        assert!(matches!(parse_redeem_reply(r#"{"error":"not understood: unknown variant `redeem`"}"#), Err(Claimed::Unsupported(_))));
        assert!(matches!(parse_redeem_reply(r#"{"error":"refused","kind":"refused"}"#), Err(Claimed::Refused(_))));
        assert!(matches!(parse_redeem_reply(r#"{"error":"none left","kind":"not_now"}"#), Err(Claimed::NotNow(_))));
        assert!(matches!(parse_redeem_reply(r#"{"error":"no record","kind":"no_record"}"#), Err(Claimed::NoRecord(_))));
        assert!(matches!(parse_redeem_reply(r#"{"error":"down","kind":"unreachable"}"#), Err(Claimed::Unreachable(_))));
        assert!(matches!(parse_redeem_reply(r#"{"error":"timed out","kind":"unclear"}"#), Err(Claimed::Unclear(_))));
        // Unknown or missing kind, or corrupt JSON, MUST map to Unclear (never NotNow).
        assert!(matches!(parse_redeem_reply(r#"{"error":"mystery","kind":"future"}"#), Err(Claimed::Unclear(_))));
        assert!(matches!(parse_redeem_reply(r#"{"error":"plain"}"#), Err(Claimed::Unclear(_))));
        assert!(matches!(parse_redeem_reply("not json"), Err(Claimed::Unclear(_))));
        // Pre-delivery SSH errors classify as Unreachable; post-delivery drops/timeouts stay Unclear.
        assert!(matches!(classify_ssh_redeem_error(olo_rex_client::RexError::SshRefused("u@h:22".into())), Claimed::Unreachable(_)));
        assert!(matches!(classify_ssh_redeem_error(olo_rex_client::RexError::SshHostUnknown("h:22".into())), Claimed::Unreachable(_)));
        assert!(matches!(classify_ssh_redeem_error(olo_rex_client::RexError::Io(std::io::Error::new(std::io::ErrorKind::ConnectionRefused, "refused"))), Claimed::Unreachable(_)));
        assert!(matches!(classify_ssh_redeem_error(olo_rex_client::RexError::Ssh("exec on h failed: closed".into())), Claimed::Unreachable(_)));
        assert!(matches!(classify_ssh_redeem_error(olo_rex_client::RexError::Ssh("sending to h failed: eof".into())), Claimed::Unclear(_)));
        assert!(matches!(classify_ssh_redeem_error(olo_rex_client::RexError::Timeout), Claimed::Unclear(_)));
    }

    /// The script, written to `OLO_POOL_SCRIPT_OUT` for a try on a host of
    /// a test's own (the rig's Fedora 44): `OLO_POOL_SCRIPT_NAME` names the
    /// program.
    /// An older host's answer is taken in whole, without Antigravity: its
    /// providers, its accounts, the requests it serves and has open, and its
    /// sign-ins keep only what survives — nothing of it is cached,
    /// aggregated, printed or forwarded.
    #[test]
    fn an_older_hosts_answer_has_antigravity_taken_out_of_it() {
        let answer = serde_json::json!({
            "providers": ["claude", "codex", "agy"],
            "accounts": [{"id": "c1", "provider": "claude"}, {"id": "g1", "provider": "agy"}],
            "served": [{"account_id": "c1", "provider": "claude"}, {"account_id": "g1", "provider": "agy"}],
            "open": [{"account_id": "g1", "provider": "agy"}],
            "sign_ins": [{"id": "c1"}, {"id": "g1"}],
            "version": 3,
        });
        let v = normalised(answer);
        assert_eq!(v["providers"], serde_json::json!(["claude", "codex"]));
        assert_eq!(v["accounts"].as_array().unwrap().len(), 1);
        assert_eq!(v["accounts"][0]["id"], "c1");
        assert_eq!(v["served"].as_array().unwrap().len(), 1);
        assert!(v["open"].as_array().unwrap().is_empty());
        assert_eq!(v["sign_ins"].as_array().unwrap().len(), 1);
        assert_eq!(v["sign_ins"][0]["id"], "c1");
        assert_eq!(v["version"], 3, "everything else as it came");
        // (An answer that isn't a status is as it came.)
        let other = serde_json::json!({"credential": {"access": "a"}});
        assert_eq!(normalised(other.clone()), other);
    }

    #[test]
    #[ignore = "writes the service script for a try on a test host: OLO_POOL_SCRIPT_OUT, OLO_POOL_SCRIPT_NAME"]
    fn the_service_script_for_a_test_host() {
        let (Ok(out), Ok(name)) = (std::env::var("OLO_POOL_SCRIPT_OUT"), std::env::var("OLO_POOL_SCRIPT_NAME")) else { return };
        std::fs::write(out, service_script(&name)).unwrap();
    }
}
