//! One pool's accounts on several machines: the desktop's pool, and a
//! pool of its own on each Rex host that has one (Ben, 2026-11-23: "it
//! shouldn't proxy through the token pool running on the user's desktop
//! because then the coding agents couldn't continue when the desktop is
//! off. what it should do is install a token pool service … that
//! automatically gets the same config/accounts as the desktop token
//! pool … the remote service itself should not require the desktop
//! token pool available, and the remote service should send requests
//! for those remote agents directly to claude/openai etc").
//!
//! **One pool renews each sign-in.** A provider's refresh token is
//! spent once: renewed by two pools, the second is refused, and a
//! provider may end the whole sign-in for it. So each account has one
//! keeper, the pool that holds its refresh token and renews it; every
//! other pool that has the account holds only its access token, which
//! all may use at once, and takes a newer one from the keeper as it
//! comes due. Since a host's pool must go on with the desktop off, an
//! account carried to a host is kept there: the desktop hands over the
//! refresh token ([`Shared::carried`]), marks the account `kept_on`
//! that host, and from then on borrows ([`Shared::borrowed`], through
//! a [`Lender`] the app gives it, which asks the host:
//! [`Shared::lend`]). Taken back ([`Shared::give_back`]) when the
//! host's pool is removed. Where the keeper can't be reached and the
//! access token has run out, the account waits, said so, and isn't
//! signed out: it is whole again when the keeper is next reached.
//!
//! What is carried never lowers what a pool has: an account's use, its
//! meters and its cooldowns are each pool's own reading of the
//! provider.

use std::{future::Future, pin::Pin, sync::Arc, time::Duration};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{Pool, Shared};
use crate::model::{Account, Credential, ObservedLimit, Provider, RemoteClaim, now};
use crate::upstream::Failure;

/// Asks an account's keeper (a host, by its id) for its sign-in, good
/// for at least so many seconds more: the app's way to that host.
pub type Lender = Arc<dyn Fn(String, String, i64) -> Pin<Box<dyn Future<Output = Result<Credential, String>> + Send>> + Send + Sync>;

/// What a borrower pool asks an account's keeper to claim (`Claimer`):
/// either a specific account (manual "Use Reset Credit…"), or any account of
/// `provider` kept by that host so a `family` request can proceed (carrying
/// the borrower's exhaustion observations and a stable `op_id` + relative
/// `timeout_secs`).
#[derive(Debug, Clone)]
pub enum ClaimAsk {
    Account { id: String, credit: Option<String>, op_id: String, timeout_secs: Option<u64>, reconcile_only: bool, observed: Vec<ObservedLimit> },
    For { provider: Provider, family: String, op_id: String, timeout_secs: Option<u64>, reconcile_only: bool, observed: Vec<ObservedLimit> },
}

/// Asks an account's keeper (a host, by its id) to claim a reset credit.
/// Returns a distinct [`RemoteClaim`] (`Redeemed` vs `AlreadyReady`) on success.
pub type Claimer = Arc<dyn Fn(String, ClaimAsk) -> Pin<Box<dyn Future<Output = Result<RemoteClaim, super::Claimed>> + Send>> + Send + Sync>;

/// The pools on Rex hosts, as the gateway shows and changes them (the
/// desktop's `hosts::Hosts`).
pub trait Hosting: Send + Sync {
    fn list(&self) -> Value;
    fn act(self: Arc<Self>, id: &str, what: &str) -> Result<(), String>;
}

/// How long before a borrowed sign-in runs out a newer one is asked
/// for (as the accounts' quotas are read, every few minutes: so a
/// keeper out of reach for a while costs nothing).
pub const BORROW_AHEAD: i64 = 2 * 3600;
/// A keeper asked for a longer-lived sign-in renews one no sooner
/// than this after its last renewal, whoever asked for that (one whose
/// sign-ins last less than [`BORROW_AHEAD`] would else be renewed at
/// every asking, and one just renewed by the keeper for itself again
/// for its first borrower: seen in the first run over SSH).
const LEND_RENEWS_EVERY: Duration = Duration::from_secs(30 * 60);
/// A keeper that couldn't be reached isn't asked again for so long (a
/// request waits for none of this: it has its answer at once).
const ASKED_AGAIN_AFTER: Duration = Duration::from_secs(60);

/// What the desktop's pool carries to a host's: every account, as it
/// is to be there.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Carried {
    /// Who carries (the desktop pool's name for itself, for people).
    pub from: String,
    /// The host's id as the carrier knows it: what `kept_on` says when
    /// the host itself is the keeper.
    pub you: String,
    pub accounts: Vec<CarriedAccount>,
    /// Set `true` by v2+ desktops that delegate claiming to the host keeper
    /// (`Ask::Redeem`); absent (`false`) from legacy v1 desktops that still
    /// claim borrowed accounts directly.
    #[serde(default)]
    pub host_claims: bool,
    /// Authoritative set of providers covered by this carry payload. Omitted
    /// accounts are only deleted on the receiver if their provider is covered
    /// here (legacy v1/v2 desktops without this field only cover Claude+Codex,
    /// so they can never delete kept Antigravity credentials on an upgraded host).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub covered_providers: Option<Vec<Provider>>,
    /// The person's "Never use usage credits" (`Saved::never_credits`), so
    /// a host's pool never turns to them either (Astra's review,
    /// 2026-11-28, #26: the switch held on the desktop alone). Absent from
    /// desktops from before it (the host's own kept then); a host from
    /// before it ignores it, and says so by `never_credits` missing from
    /// its status.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub never_credits: Option<bool>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct CarriedAccount {
    pub id: String,
    pub name: String,
    pub provider: Provider,
    pub created: i64,
    pub enabled: bool,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub plan: Option<String>,
    #[serde(default)]
    pub org: Option<String>,
    #[serde(default)]
    pub separate: bool,
    /// Its keeper: `you` (this host keeps it), another host's id, or
    /// none (the carrier does).
    #[serde(default)]
    pub kept_on: Option<String>,
    /// Its sign-in as the carrier has it: with a refresh token only
    /// when the host is to keep it and the carrier still holds one (a
    /// handover, or a sign-in made anew on the desktop).
    #[serde(default)]
    pub credential: Option<Credential>,
    /// The number of the sign-in `credential` is of (`Account::login`; 0
    /// from a carrier from before): one later than the host's is the
    /// carrier's word that it was signed in anew, and it replaces the
    /// host's whatever each lasts; the host answers which it keeps
    /// (`hosted_status`), and the carrier gives up its refresh token only
    /// for that one (Astra's second review, 2026-11-28, #4).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub login: i64,
}

fn is_zero(n: &i64) -> bool {
    *n == 0
}

impl std::fmt::Debug for CarriedAccount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CarriedAccount").field("id", &self.id).field("name", &self.name).field("kept_on", &self.kept_on).finish_non_exhaustive()
    }
}

/// Whether account `a` (with a refresh token here: `renewable`) is handed
/// to `host` to keep: it is kept here, and not kept here for another host
/// (a moving account's, for the host it moves to).
fn handed_to(a: &crate::model::Account, renewable: bool, host: &str, now: i64) -> bool {
    a.kept_on.is_none() && renewable && a.redeeming.is_none() && a.kept_for_host(now).is_none_or(|h| h == host) && a.reauth_pending_host.as_deref().is_none_or(|h| h == host)
}

/// What is carried to `host` now (`Shared::would_carry_supported`), the
/// pool held: every account of `supported`'s, and for each its sign-in as
/// that host is to have it.
fn carried_now(p: &Pool, host: &str, from: &str, supported: &[Provider]) -> Carried {
    let accounts = p
        .saved
        .accounts
        .iter()
        .filter(|a| supported.contains(&a.provider))
        .map(|a| {
            // (One this pool still keeps would be handed to the host,
            // unless it is kept here for another.)
            let kept_for = a.kept_for_host(crate::model::now()).map(str::to_owned).or_else(|| a.reauth_pending_host.clone());
            let kept_on = a.kept_on.clone().or_else(|| match kept_for {
                Some(other) if other != host => Some(other),
                _ => (a.redeeming.is_none() && p.saved.credentials.get(&a.id).is_some_and(|c| c.refresh.is_some())).then(|| host.to_owned()),
            });
            let credential = p.saved.credentials.get(&a.id).cloned().map(|mut c| {
                if kept_on.as_deref() != Some(host) {
                    c.refresh = None;
                }
                c
            });
            CarriedAccount {
                id: a.id.clone(),
                name: a.name.clone(),
                provider: a.provider,
                created: a.created,
                enabled: a.enabled,
                email: a.email.clone(),
                plan: a.plan.clone(),
                org: a.org.clone(),
                separate: a.separate,
                kept_on,
                credential,
                login: a.login,
            }
        })
        .collect();
    Carried { from: from.to_owned(), you: host.to_owned(), accounts, host_claims: true, covered_providers: Some(supported.to_vec()), never_credits: Some(p.saved.never_credits) }
}

/// Whether a host's answer (`status`) says it keeps account `id`'s sign-in,
/// the one numbered `login` (`Account::login`) this pool has: a host from
/// before the numbers says none, and is taken at its word.
pub(crate) fn kept_there(status: &Value, id: &str, login: i64) -> bool {
    status["sign_ins"]
        .as_array()
        .is_some_and(|all| all.iter().any(|s| s["id"].as_str() == Some(id) && s["kept"].as_bool() == Some(true) && s.get("login").is_none_or(|l| l.as_i64().unwrap_or(0) == login)))
}

/// The accounts of `supported`'s this pool keeps that go to `host` with
/// the next carrying (`mark_handed`), sorted, the pool held.
fn to_hand(p: &Pool, host: &str, supported: &[Provider]) -> Vec<String> {
    let now = crate::model::now();
    let mut handed: Vec<String> = p
        .saved
        .accounts
        .iter()
        .filter(|a| supported.contains(&a.provider))
        .filter(|a| handed_to(a, p.saved.credentials.get(&a.id).is_some_and(|c| c.refresh.is_some()), host, now))
        .map(|a| a.id.clone())
        .collect();
    handed.sort();
    handed
}

/// The accounts of `supported`'s this pool keeps that go to `host` with
/// this carrying, marked kept there, the pool held (never one kept here
/// for another host: a moving account's, for the host it moves to; never
/// a provider the host doesn't know). Each, with what it was kept for
/// before: put back should the marks not be kept.
fn mark_handed(p: &mut Pool, host: &str, supported: &[Provider]) -> Vec<(String, Option<(String, i64)>)> {
    let handed = to_hand(p, host, supported);
    let mut marked = Vec::with_capacity(handed.len());
    for id in handed {
        if let Some(a) = p.account_mut(&id) {
            a.kept_on = Some(host.to_owned());
            marked.push((id, a.kept_for.take()));
        }
    }
    marked
}

/// Whether a keeper's reply describes a sign-in/auth problem on the keeper
/// itself (as opposed to a transport/SSH reachability error).
fn is_keeper_auth_error(why: &str) -> bool {
    let low = why.to_ascii_lowercase();
    ["no refresh token", "sign in again", "no such account", "no sign-in", "invalid_grant", "signed out", "unauthorized", "refused", "revoked", "token expired"]
        .iter()
        .any(|needle| low.contains(needle))
}

fn keeper_failure(keeper: &str, why: &str) -> String {
    if is_keeper_auth_error(why) {
        format!("Its sign-in kept on {keeper} could not be renewed ({}).", why.trim_end_matches('.'))
    } else {
        format!("Its sign-in is kept on {keeper}, which can’t be reached now.")
    }
}

impl Shared {
    /// This pool is a Rex host's from now on.
    pub fn set_hosted(&self) {
        self.hosted.store(true, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn is_hosted(&self) -> bool {
        self.hosted.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Where this pool's own work runs, for one that doesn't serve (a
    /// test's: the gateway sets its own as it starts).
    pub fn set_runtime(&self, runtime: tokio::runtime::Handle) {
        *self.runtime.lock().unwrap() = Some(runtime);
    }

    pub fn set_hosting(&self, hosting: Option<Arc<dyn Hosting>>) {
        *self.hosting.lock().unwrap() = hosting;
    }

    pub fn hosting(&self) -> Option<Arc<dyn Hosting>> {
        self.hosting.lock().unwrap().clone()
    }

    /// How the hosts' pools stand has changed (`hosts::Hosts` says so
    /// at each change): whoever waits on `/pool/hosts?after=` is
    /// answered.
    pub fn hosts_changed(&self) {
        self.hosts_seen.send_modify(|stamp| *stamp += 1);
    }

    pub fn hosts_seen(&self) -> tokio::sync::watch::Receiver<u64> {
        self.hosts_seen.subscribe()
    }

    /// `told` is called (from any thread) whenever the accounts or
    /// their sign-ins change here.
    pub fn on_accounts(&self, told: impl Fn() + Send + Sync + 'static) {
        *self.accounts_changed.lock().unwrap() = Some(Box::new(told));
    }

    /// The way to the keepers of the accounts kept elsewhere.
    pub fn set_lender(&self, lender: Option<Lender>) {
        *self.lender.lock().unwrap() = lender;
    }

    /// The way to ask an account's keeper to claim a reset credit.
    pub fn set_claimer(&self, claimer: Option<Claimer>) {
        *self.claimer.lock().unwrap() = claimer;
    }

    pub(super) fn claimer(&self) -> Option<Claimer> {
        self.claimer.lock().unwrap().clone()
    }

    /// The sign-in of an account kept on `keeper`, for `fresh`: the one
    /// there is while it does; a newer one from the keeper when it is
    /// `due` (or was refused). Transport errors leave the account waiting
    /// (not signed out); explicit keeper auth errors are surfaced as such,
    /// and if this desktop still holds the refresh token (an unfinished
    /// handover), a re-carry to `keeper` is triggered immediately.
    pub(super) async fn borrowed(&self, id: &str, keeper: &str, current: Credential, due: bool, refused: bool) -> Result<Credential, Failure> {
        if !due {
            return Ok(current);
        }
        let lasts = current.expires_at.is_none_or(|t| t > now());
        let default_waits = || format!("Its sign-in is kept on {keeper}, which can’t be reached now.");
        let lender = self.lender.lock().unwrap().clone();
        let recent = self.asked.lock().unwrap().get(id).and_then(|(at, why)| (at.elapsed() < ASKED_AGAIN_AFTER).then(|| why.clone()));
        if lender.is_none() || recent.is_some() {
            return if lasts && !refused { Ok(current) } else { Err(Failure::Other(recent.unwrap_or_else(default_waits))) };
        }
        let lender = lender.unwrap();
        // If this desktop still holds the refresh token for an account marked
        // `kept_on == keeper`, handover never finished — trigger a re-carry so
        // the keeper gets the refresh token instead of looping Ask::Lend!
        if current.refresh.is_some() {
            if let Some(hosting) = self.hosting() {
                let _ = hosting.act(keeper, "sync");
            }
            let msg = format!("Its sign-in kept on {keeper} is waiting for sync to finish handing over credentials.");
            self.asked.lock().unwrap().insert(id.to_owned(), (std::time::Instant::now(), msg.clone()));
            return if lasts && !refused { Ok(current) } else { Err(Failure::Other(msg)) };
        }
        let lent = lender(keeper.to_owned(), id.to_owned(), BORROW_AHEAD + 600).await;
        // What the account holds now, the loan asked for: signed in here
        // meanwhile (its own sign-in, kept here now, refresh token and
        // all), that stays and is used, never the keeper's late loan
        // without one, nor the old token (Astra's review, 2026-11-28);
        // carried elsewhere, or removed: nothing written, no wait kept
        // for this keeper.
        let since = {
            let p = self.pool.lock().unwrap();
            super::since(&p, id, &current, Some(keeper))
        };
        match (lent, since) {
            (_, super::Since::Newer(newer)) => Ok(newer),
            (Ok(mut newer), held) => {
                // (Only what is used is kept here: never its refresh token.)
                newer.refresh = None;
                if newer.account_id.is_none() {
                    newer.account_id = current.account_id.clone();
                }
                self.asked.lock().unwrap().remove(id);
                let changed = newer.access != current.access || newer.account_id != current.account_id;
                match held {
                    super::Since::Held if changed => {
                        let newer = {
                            let mut p = self.pool.lock().unwrap();
                            // (Checked again as it's written: the lock was
                            // let go.)
                            match super::since(&p, id, &current, Some(keeper)) {
                                super::Since::Held => {}
                                super::Since::Newer(newer) => return Ok(newer),
                                super::Since::Moved => return Ok(newer),
                            }
                            let newer = super::with_found(&p, id, newer);
                            p.saved.credentials.insert(id.to_owned(), newer.clone());
                            newer
                        };
                        self.touch();
                        Ok(newer)
                    }
                    // (Carried as it was: the keeper's loan, for this
                    // request, kept by whoever keeps it now.)
                    super::Since::Moved if changed && self.pool.lock().unwrap().account(id).is_some() => Ok(newer),
                    super::Since::Held if lasts && !refused => Ok(current),
                    super::Since::Moved if self.pool.lock().unwrap().account(id).is_none() => Err(Failure::Refused("No sign-in".into())),
                    _ => Err(Failure::Other(default_waits())),
                }
            }
            (Err(why), held) => {
                tracing::info!("pool: asking {keeper} for a sign-in: {why}");
                let msg = keeper_failure(keeper, &why);
                if !matches!(held, super::Since::Held) {
                    return Err(Failure::Other(msg));
                }
                self.asked.lock().unwrap().insert(id.to_owned(), (std::time::Instant::now(), msg.clone()));
                if lasts && !refused { Ok(current) } else { Err(Failure::Other(msg)) }
            }
        }
    }

    /// A newer sign-in asked of the keeper for every account kept
    /// elsewhere whose own runs out within [`BORROW_AHEAD`]: with the
    /// quotas' reading, so a request never waits for it. Stopped once this
    /// copy has handed over (`drain.retired`).
    pub async fn borrow_ahead(&self) {
        if self.drain.retired() {
            return;
        }
        let due: Vec<(String, Provider)> = {
            let p = self.pool.lock().unwrap();
            let t = now();
            p.saved
                .accounts
                .iter()
                .filter(|a| a.provider.is_served())
                .filter(|a| a.kept_on.is_some() && a.enabled)
                .filter(|a| p.saved.credentials.get(&a.id).is_some_and(|c| c.expires_at.is_some_and(|e| e - t < BORROW_AHEAD)))
                .map(|a| (a.id.clone(), a.provider))
                .collect()
        };
        for (id, provider) in due {
            if self.drain.retired() {
                break;
            }
            let _ = self.fresh(&id, provider, None, BORROW_AHEAD).await;
        }
    }

    /// The keeper's side: account `id`'s sign-in for a borrower, good
    /// for `at_least` seconds more where that can be had (renewed first
    /// if it runs out sooner, but not twice in half an hour), without
    /// its refresh token.
    pub async fn lend(&self, id: &str, at_least: i64) -> Result<Credential, String> {
        let (provider, kept_elsewhere) = {
            let p = self.pool.lock().unwrap();
            let a = p.account(id).ok_or("no such account")?;
            (a.provider, a.kept_on.is_some())
        };
        let lately = self.lent.lock().unwrap().get(id).is_some_and(|at| at.elapsed() < LEND_RENEWS_EVERY);
        let within = if kept_elsewhere || lately { 60 } else { at_least };
        let mut c = self.fresh(id, provider, None, within).await.map_err(|e| e.to_string())?;
        c.refresh = None;
        Ok(c)
    }

    /// The keeper gives an account's sign-in back, whole, to `to`, and
    /// renews it no more: asked again, it gives the same (an answer
    /// lost on the way loses nothing). Its refresh token goes from here
    /// when what is next carried says the account is kept elsewhere.
    pub async fn give_back(&self, id: &str, to: &str) -> Result<(Credential, i64), String> {
        let provider = self.pool.lock().unwrap().account(id).map(|a| a.provider);
        let gate = provider.map(|p| self.claims_gate(p));
        let _gate_held = match &gate {
            Some(g) => Some(g.lock().await),
            None => None,
        };
        let lock = self.lock_for(id);
        let _held = lock.lock().await;
        let c = {
            let mut p = self.pool.lock().unwrap();
            if p.account(id).is_some_and(|a| a.redeeming.is_some()) {
                return Err("A reset credit claim for this account is still pending; reconcile it before moving its sign-in.".into());
            }
            let c = p.saved.credentials.get(id).cloned().ok_or("no sign-in for it here")?;
            if c.refresh.is_none() {
                return Err("its sign-in isn’t kept here".into());
            }
            let Some(a) = p.account_mut(id) else { return Err("no such account here".into()) };
            let before = a.kept_on.replace(to.to_owned());
            (c, a.login, before)
        };
        let (c, login, before) = c;
        // (Given up here, in the vault, before it's given back: never both
        // pools keeping it after a restart; Astra's and Neon's third
        // reviews, 2026-11-29, #4 and #2. Not kept: kept here as before, and
        // said.)
        self.touch();
        if let Err(e) = super::blocking(|| self.keep(Duration::from_secs(10))) {
            if let Some(a) = self.pool.lock().unwrap().account_mut(id) {
                a.kept_on = before;
            }
            self.touch();
            return Err(format!("Giving its sign-in back couldn’t be kept here: {e}"));
        }
        Ok((c, login))
    }

    /// What the desktop's pool carried, taken in: its accounts are this
    /// pool's accounts (new ones added, ones no longer carried removed
    /// unless they are answering now, names and pauses followed), and
    /// each sign-in as [`CarriedAccount::credential`] says. Answers how
    /// the pool stands after ([`Shared::hosted_status`]).
    pub fn carried(self: &Arc<Self>, carried: Carried) -> Result<Value, String> {
        let mut renewed = Vec::new();
        let mut removed = Vec::new();
        // (Signed in as another account: what's timed of the old one's
        // reads goes too, after.)
        let mut others: Vec<String> = Vec::new();
        // (Each sign-in this carry has this pool keep, with its account's
        // whole row and sign-in as they were before it: put back, whole,
        // should this carry not be kept.)
        let mut kept_before: Vec<(String, Option<Credential>, Option<Account>)> = Vec::new();
        {
            let mut p = self.pool.lock().unwrap();
            if !p.loaded {
                return Err(p.error.clone().unwrap_or_else(|| "The pool’s accounts aren’t open yet.".into()));
            }
            // If carried by a legacy v1 desktop (`host_claims == false`), let it
            // keep claiming so we never double-claim; once a v2 desktop carries
            // (`host_claims == true`), this host claims autonomously.
            p.saved.legacy_desktop_claims = !carried.host_claims;
            if let Some(never) = carried.never_credits {
                p.saved.never_credits = never;
            }
            for c in &carried.accounts {
                let row_before = p.account(&c.id).cloned();
                if p.account(&c.id).is_none() {
                    p.saved.accounts.push(Account::new(c.id.clone(), c.name.clone(), c.provider));
                }
                let kept_elsewhere = match &c.kept_on {
                    Some(host) if *host == carried.you => None,
                    Some(host) => Some(host.clone()),
                    None => Some(carried.from.clone()),
                };
                let prev_email = p.account(&c.id).and_then(|a| a.email.clone());
                let row_login = p.account(&c.id).map_or(0, |a| a.login);
                let ours = p.saved.credentials.get(&c.id).cloned();
                // Signed in anew on the desktop since the sign-in here
                // (`CarriedAccount::login`): the desktop's word that its
                // sign-in replaces this one, whatever each lasts; one older
                // than this one's is never taken.
                let fresh_login = c.login > row_login;
                let older_login = c.login != 0 && c.login < row_login;
                // Signed in as another account on the desktop: the one it
                // was here, its meters, waits, usage credits' marks and reset
                // credits, goes with the sign-in it's given, as there
                // (`new_identity`; Astra's review, 2026-11-28, #12: the host's
                // kept the old one's, and turned the new one away). One
                // decision, for which sign-in is taken and what's cleared
                // with it alike: by the emails where both are known, else,
                // as the desktop's own `reauth_locked` has it, a sign-in
                // made anew is another's (Neon's and Astra's second reviews,
                // #6 and #4: with an email on one side alone it was taken
                // for the same account, and turned away by its expiry).
                let another = match (&prev_email, &c.email) {
                    (Some(old), Some(new)) => !old.eq_ignore_ascii_case(new),
                    _ => fresh_login && ours.is_some(),
                };
                let same_identity = !another;
                let take = match (&c.credential, &ours) {
                    // A refresh token carried: this pool keeps it from now (a
                    // handover, or signed in anew on the desktop).
                    // Always accept when we have no credential or only a lent
                    // access token (`refresh: None`), even if `o.access == theirs.access`
                    // (promoting a borrower host to keeper!). When we already
                    // hold a refresh token as keeper, only replace on a genuinely
                    // newer re-sign-in so a replay never overwrites a rotated token.
                    (Some(theirs), ours) if theirs.refresh.is_some() && kept_elsewhere.is_none() => match ours {
                        None => Some(theirs.clone()),
                        Some(o) if o.refresh.is_none() => {
                            let mut next = theirs.clone();
                            if same_identity && next.account_id.is_none() {
                                next.account_id = o.account_id.clone();
                            }
                            if same_identity && super::newer(o, theirs) {
                                next.access = o.access.clone();
                                next.expires_at = o.expires_at;
                            }
                            Some(next)
                        }
                        Some(o) => (!older_login
                            && (another || fresh_login || (o.refresh != theirs.refresh && o.access != theirs.access && theirs.expires_at.unwrap_or(i64::MAX) >= o.expires_at.unwrap_or(0))))
                        .then(|| theirs.clone()),
                    },
                    // Lent: taken where this pool isn't the keeper, and it is newer.
                    (Some(theirs), ours) if kept_elsewhere.is_some() => {
                        let mut lent = theirs.clone();
                        lent.refresh = None;
                        if let Some(o) = ours
                            && same_identity
                            && lent.account_id.is_none()
                        {
                            lent.account_id = o.account_id.clone();
                        }
                        (!older_login && ours.as_ref().is_none_or(|o| another || fresh_login || (o.access != lent.access && lent.expires_at.unwrap_or(0) >= o.expires_at.unwrap_or(0)))).then_some(lent)
                    }
                    _ => None,
                };
                if let Some(credential) = take {
                    if another {
                        super::new_identity(&mut p, &c.id);
                        others.push(c.id.clone());
                    }
                    // (Kept here from now: given back as it was, should
                    // this carry not be kept, `kept_before`; and used for
                    // nothing, neither chosen, lent nor renewed, until the
                    // vault has it, `Pool::unsaved`: Neon's and Astra's third
                    // reviews, 2026-11-29, #1 and #5: a request rotated it
                    // during a save that then failed.)
                    if credential.refresh.is_some() && kept_elsewhere.is_none() {
                        kept_before.push((c.id.clone(), ours.clone(), row_before.clone()));
                        super::taken_in(&mut p, &c.id);
                    }
                    p.saved.credentials.insert(c.id.clone(), credential);
                    if let Some(a) = p.account_mut(&c.id)
                        && c.login > a.login
                    {
                        a.login = c.login;
                    }
                    renewed.push(c.id.clone());
                } else if let Some(mine) = p.saved.credentials.get_mut(&c.id) {
                    if kept_elsewhere.is_some() {
                        // (Kept elsewhere now: the refresh token given back goes.)
                        mine.refresh = None;
                    }
                    if !same_identity {
                        mine.account_id = None;
                    }
                }
                let a = p.account_mut(&c.id).expect("there or just added");
                (a.name, a.created, a.enabled, a.separate) = (c.name.clone(), c.created, c.enabled, c.separate);
                let is_renewed = renewed.contains(&c.id);
                // (Another account's now: its email and plan as the desktop
                // says them, none kept of the old one's.)
                if is_renewed && another {
                    (a.email, a.plan) = (c.email.clone(), c.plan.clone());
                } else {
                    a.email = c.email.clone().or(a.email.take());
                    a.plan = c.plan.clone().or(a.plan.take());
                }
                // On a replacement sign-in without an explicit org, drop any
                // stale org UUID so `/api/oauth/profile` heals the real one.
                a.org = if is_renewed && c.org.is_none() { None } else { c.org.clone().or(a.org.take()) };
                a.kept_on = kept_elsewhere;
                if a.kept_on.is_some() {
                    a.redeeming = None;
                }
                if is_renewed {
                    a.signed_out = None;
                    // (Not an Antigravity account's refusals, carried as
                    // itself: they're of its quota at Google, not of a
                    // sign-in. Another account carried in has them cleared,
                    // `new_identity`; Opus's and Astra's third reviews, #4
                    // and #6.)
                    if a.provider != Provider::Antigravity {
                        a.cooldown_until = None;
                    }
                }
            }
            // Only remove omitted accounts whose provider is authoritatively
            // covered by this carry payload (legacy desktops without
            // `covered_providers` only cover Claude + Codex, never Antigravity).
            let covered: &[Provider] = match carried.covered_providers.as_deref() {
                Some(list) => list,
                None => &[Provider::Claude, Provider::Codex],
            };
            let gone: Vec<String> = p.saved.accounts.iter().filter(|a| covered.contains(&a.provider) && !carried.accounts.iter().any(|c| c.id == a.id)).map(|a| a.id.clone()).collect();
            for id in gone {
                if p.busy(&id) || p.account(&id).is_some_and(|a| a.redeeming.is_some()) {
                    // (Answering or claiming now: paused, and gone the next time.)
                    if let Some(a) = p.account_mut(&id) {
                        a.enabled = false;
                    }
                } else {
                    super::settle_unclear_claims(&mut p, &id);
                    p.saved.accounts.retain(|a| a.id != id);
                    p.saved.credentials.remove(&id);
                    p.resets.remove(&id);
                    p.reset_at.remove(&id);
                    p.last_reset.remove(&id);
                    p.keeper_reset_id.retain(|(_, aid), _| aid != &id);
                    removed.push(id);
                }
            }
        }
        for id in renewed.iter().chain(removed.iter()) {
            self.forget_kept(id);
        }
        // (The old one's reads' times gone with it: B's read at once, never
        // put off by A's backoff; Neon's second review, #6.)
        for id in &others {
            self.due.lock().unwrap().remove(id);
            self.credits_due.lock().unwrap().remove(id);
            self.credits_fetched.lock().unwrap().remove(id);
            self.profile_tried.lock().unwrap().remove(id);
        }
        self.touch();
        // Kept only once the vault has it: what this host says it keeps,
        // the desktop gives up its own copy of (`handed_over`), so it's
        // said only of what a restart would find here. Not written, the
        // sign-ins this carry would have had kept here go back to what
        // they were, never renewed from memory alone, and the carry fails,
        // the desktop keeping its own (Astra's second review, 2026-11-28,
        // #2: with the disk full, "kept" was said from memory, the desktop
        // let go of its copy, and a restart lost the only one).
        if let Err(e) = super::blocking(|| self.keep(Duration::from_secs(10))) {
            {
                let mut p = self.pool.lock().unwrap();
                for (id, before, row) in kept_before {
                    match before {
                        Some(c) => {
                            p.saved.credentials.insert(id.clone(), c);
                        }
                        None => {
                            p.saved.credentials.remove(&id);
                        }
                    }
                    // (The account's whole row as it was: its email, plan,
                    // custody and meters with its sign-in, never the
                    // carried one's beside the old sign-in.)
                    match row {
                        Some(row) => {
                            if let Some(a) = p.account_mut(&id) {
                                *a = row;
                            }
                        }
                        None => p.saved.accounts.retain(|a| a.id != id),
                    }
                    p.unsaved.remove(&id);
                    p.deferred.remove(&id);
                }
            }
            self.touch();
            return Err(format!("What was carried couldn’t be kept here: {e}"));
        }
        self.sync_soon(None);
        self.capture(false);
        Ok(self.hosted_status())
    }

    /// As [`Self::carry_to_supported`], holding every provider's claim gate across
    /// the ownership transition so no in-flight local claim can race a handover.
    pub async fn carry_to_checked(&self, host: &str, from: &str) -> Result<Option<Carried>, String> {
        self.carry_to_checked_supported(host, from, &Provider::SERVED).await
    }

    /// As [`Self::carry_to_checked`], restricting ownership handover and carried
    /// accounts to providers in `supported` (for rolling upgrades against older
    /// hosts that don't yet know `Provider::Antigravity`).
    ///
    /// None while an account it would carry has a sign-in just taken in
    /// that isn't in the vault yet (`Pool::unsaved`): nothing's carried then,
    /// the host keeping what it has (left out, its account would go from
    /// there; carried, the host would give up the refresh token it keeps
    /// for one only this pool's memory has: Astra's review, 2026-11-28, #4),
    /// and its save carries again (`Shared::saved_sign_ins`).
    ///
    /// None too while the vault isn't open (the keyring locked): the
    /// pool's accounts aren't known yet, and an empty carrying would have
    /// the host remove its own, those it keeps the only sign-in of (Astra's
    /// second review, 2026-11-28, #1); its opening carries again
    /// (`Shared::launch`). Looked at, marked and taken under one lock, so
    /// nothing taken in between is carried as handed over unmarked (#3;
    /// Neon's, #7), and the marks kept in the vault before it goes: not
    /// kept, they're taken back, and nothing goes (#2).
    pub async fn carry_to_checked_supported(&self, host: &str, from: &str, supported: &[Provider]) -> Result<Option<Carried>, String> {
        let gates: Vec<_> = Provider::SERVED.into_iter().map(|p| self.claims_gate(p)).collect();
        let mut held = Vec::with_capacity(gates.len());
        for g in &gates {
            held.push(g.lock().await);
        }
        // Each account to be handed over waits for a renewal of it under
        // way, its renewal's lock held till the hand-over is kept: never a
        // refresh token being spent handed to its keeper, the renewed one
        // dropped as custody moved (Astra's third review, 2026-11-29, #2).
        // Those to hand over looked at again with their locks held; one
        // that became one meanwhile, looked for again (a few times at most).
        let mut renewals = Vec::new();
        let (carried, marked) = 'held: {
            for _ in 0..3 {
                let wanted = {
                    let p = self.pool.lock().unwrap();
                    to_hand(&p, host, supported)
                };
                renewals.clear();
                for id in &wanted {
                    renewals.push(self.lock_for(id).lock_owned().await);
                }
                let mut p = self.pool.lock().unwrap();
                if !p.loaded || p.saved.accounts.iter().any(|a| supported.contains(&a.provider) && p.unsaved.contains_key(&a.id)) {
                    return Ok(None);
                }
                if to_hand(&p, host, supported).iter().all(|id| wanted.contains(id)) {
                    let marked = mark_handed(&mut p, host, supported);
                    break 'held (carried_now(&p, host, from, supported), marked);
                }
            }
            return Err("Its accounts changed as they were handed over; it's tried again in a moment.".into());
        };
        if !marked.is_empty() {
            self.touch();
            if let Err(e) = super::blocking(|| self.keep(Duration::from_secs(10))) {
                {
                    let mut p = self.pool.lock().unwrap();
                    for (id, kept_for) in marked {
                        if let Some(a) = p.account_mut(&id)
                            && a.kept_on.as_deref() == Some(host)
                        {
                            (a.kept_on, a.kept_for) = (None, kept_for);
                        }
                    }
                }
                self.touch();
                return Err(format!("Handing its sign-ins over couldn’t be kept here: {e}"));
            }
        }
        drop(renewals);
        drop(held);
        Ok(Some(carried))
    }

    /// The desktop's side. What is carried to `host` now: every
    /// account, and for each its sign-in as that host is to have it.
    /// An account this pool keeps is handed to the host with this:
    /// marked `kept_on` it first, and saved, so that from here on this
    /// pool never renews it, whatever becomes of the message (a token
    /// both might spend is the one thing that must not be); its refresh
    /// token goes with every carrying until the host says it keeps it
    /// ([`Self::handed_over`]). One kept on another host is carried as
    /// lent, with the access token there is.
    pub fn carry_to(&self, host: &str, from: &str) -> Carried {
        self.carry_to_supported(host, from, &Provider::SERVED)
    }

    pub fn carry_to_supported(&self, host: &str, from: &str, supported: &[Provider]) -> Carried {
        let (carried, marked) = {
            let mut p = self.pool.lock().unwrap();
            let marked = mark_handed(&mut p, host, supported);
            (carried_now(&p, host, from, supported), marked)
        };
        if !marked.is_empty() {
            self.touch();
            self.flush();
        }
        carried
    }

    /// What [`Self::carry_to`] would carry to `host`, nothing marked: to
    /// know whether the host has what is here.
    pub fn would_carry(&self, host: &str, from: &str) -> Carried {
        self.would_carry_supported(host, from, &Provider::SERVED)
    }

    pub fn would_carry_supported(&self, host: &str, from: &str, supported: &[Provider]) -> Carried {
        carried_now(&self.pool.lock().unwrap(), host, from, supported)
    }

    /// `host` answered a carrying with how it stands: each account it
    /// says it keeps is its to renew, and its refresh token goes from
    /// here. Whether anything went.
    pub fn handed_over(&self, host: &str, status: &Value) -> bool {
        let mut went = false;
        let mut cleared_pending = false;
        {
            let mut p = self.pool.lock().unwrap();
            // (Kept there as the very sign-in this pool has: one the host
            // turned away, keeping its own, never costs this pool its
            // refresh token; `kept_there`.)
            let ours: Vec<String> = p.saved.accounts.iter().filter(|a| a.kept_on.as_deref() == Some(host) && kept_there(status, &a.id, a.login)).map(|a| a.id.clone()).collect();
            for id in ours {
                if let Some(a) = p.account_mut(&id)
                    && a.reauth_pending_host.as_deref() == Some(host)
                {
                    a.reauth_pending_host = None;
                    cleared_pending = true;
                }
                if let Some(c) = p.saved.credentials.get_mut(&id)
                    && c.refresh.take().is_some()
                {
                    went = true;
                }
            }
        }
        if went || cleared_pending {
            self.touch();
            self.flush();
        }
        went
    }

    /// An account's sign-in came back whole from the host that kept it
    /// ([`Self::give_back`] there): this pool keeps it again.
    pub fn took_back(&self, id: &str, credential: Credential) -> Result<(), String> {
        self.took_back_for(id, credential, None)
    }

    /// As [`Self::took_back`], kept here for host `for_host` alone (an
    /// account moving to it, Rex's move: the next host carried to is never
    /// another's).
    pub fn took_back_for(&self, id: &str, credential: Credential, for_host: Option<&str>) -> Result<(), String> {
        {
            let mut p = self.pool.lock().unwrap();
            p.saved.credentials.insert(id.to_owned(), credential);
            if let Some(a) = p.account_mut(id) {
                a.kept_on = None;
                a.reauth_pending_host = None;
                a.kept_for = for_host.map(|h| (h.to_owned(), crate::model::now()));
            }
        }
        self.kept_back()
    }

    /// As [`Self::took_back_for`], for the sign-in of account `id` that
    /// `host` kept as of the sign-in numbered `login` (`Account::login`,
    /// as it was when it was asked for): taken only while the account is
    /// still that sign-in's, kept there. One signed in anew here meanwhile
    /// keeps that one, the host's older one never put over it (Astra's
    /// second review, 2026-11-28, #18: A's came back over B's, B's pending
    /// hand-over cleared with it). Kept in the vault before this answers:
    /// only then may the host's copy go (#2).
    ///
    /// `theirs`: the number of the sign-in the host gave back, as it says
    /// (a host from before the numbers says none): one that isn't the one
    /// asked for is never taken over this pool's (Astra's third review,
    /// 2026-11-29, #3: A's came back over B's, B's number kept). Whatever
    /// isn't the sign-in asked for, kept there, is never put over what's
    /// here, whether or not this pool can renew its own (Neon's third, #2:
    /// one handed to another host since was taken from it). Not kept in the
    /// vault, all of it is put back as it was, so the host's copy stays and
    /// a retry asks for it again (Astra's third, #1: the retry found nothing
    /// kept there and removed the host, the only saved copy with it).
    pub fn took_back_from(&self, host: &str, id: &str, login: i64, theirs: Option<i64>, credential: Credential, for_host: Option<&str>) -> Result<(), String> {
        let before = {
            let mut p = self.pool.lock().unwrap();
            let prev = p.saved.credentials.get(id).cloned();
            let Some(a) = p.account_mut(id) else { return Ok(()) };
            let before = (a.kept_on.clone(), a.reauth_pending_host.clone(), a.kept_for.clone(), prev);
            let still = a.login == login && a.kept_on.as_deref() == Some(host) && theirs.is_none_or(|t| t == login);
            if !still {
                // (Not the sign-in asked for: this pool's own kept, only
                // what was this host's let go.)
                if a.reauth_pending_host.as_deref() == Some(host) {
                    a.reauth_pending_host = None;
                }
                if a.kept_on.as_deref() == Some(host) {
                    a.kept_on = None;
                }
            } else {
                (a.kept_on, a.reauth_pending_host) = (None, None);
                a.kept_for = for_host.map(|h| (h.to_owned(), crate::model::now()));
                p.saved.credentials.insert(id.to_owned(), credential);
            }
            before
        };
        if let Err(e) = self.kept_back() {
            {
                let mut p = self.pool.lock().unwrap();
                let (kept_on, pending, kept_for, prev) = before;
                if let Some(a) = p.account_mut(id) {
                    (a.kept_on, a.reauth_pending_host, a.kept_for) = (kept_on, pending, kept_for);
                }
                match prev {
                    Some(c) => {
                        p.saved.credentials.insert(id.to_owned(), c);
                    }
                    None => {
                        p.saved.credentials.remove(id);
                    }
                }
            }
            self.touch();
            return Err(e);
        }
        Ok(())
    }

    /// A sign-in taken back from a host kept in the vault, and said so:
    /// only then is the host's copy let go.
    fn kept_back(&self) -> Result<(), String> {
        self.touch();
        super::blocking(|| self.keep(Duration::from_secs(10)))
    }

    /// What is kept here for a host that no longer has a pool let go of:
    /// any host may have it again (Go Back, a move given up).
    pub fn release_kept_for(&self, has_pool: &dyn Fn(&str) -> bool) {
        let mut changed = false;
        {
            let mut p = self.pool.lock().unwrap();
            for a in p.saved.accounts.iter_mut() {
                if a.kept_for.as_ref().is_some_and(|(h, _)| !has_pool(h)) {
                    a.kept_for = None;
                    changed = true;
                }
                if a.reauth_pending_host.as_deref().is_some_and(|h| !has_pool(h)) {
                    a.reauth_pending_host = None;
                    changed = true;
                }
            }
        }
        if changed {
            self.touch();
            self.flush();
        }
    }

    /// Accounts marked `kept_on == Some(host)` that still hold a local
    /// refresh token here (handover not yet accepted by `host`).
    pub fn unaccepted_handovers(&self, host: &str) -> Vec<String> {
        let p = self.pool.lock().unwrap();
        p.saved.accounts.iter().filter(|a| a.kept_on.as_deref() == Some(host)).filter(|a| p.saved.credentials.get(&a.id).is_some_and(|c| c.refresh.is_some())).map(|a| a.id.clone()).collect()
    }

    /// The accounts kept on `host`.
    pub fn kept_on(&self, host: &str) -> Vec<String> {
        self.kept_on_as(host).into_iter().map(|(id, _)| id).collect()
    }

    /// The accounts kept on `host`, each with the number of its sign-in
    /// (`Account::login`): what taking them back is checked against
    /// (`took_back_from`).
    pub fn kept_on_as(&self, host: &str) -> Vec<(String, i64)> {
        self.pool.lock().unwrap().saved.accounts.iter().filter(|a| a.kept_on.as_deref() == Some(host)).map(|a| (a.id.clone(), a.login)).collect()
    }

    /// Whether the pool's accounts are open (the vault read): before, what
    /// it knows of them is nothing, never that there are none.
    pub fn is_open(&self) -> bool {
        self.pool.lock().unwrap().loaded
    }

    /// `work` done on the gateway's own threads and waited for, from a
    /// thread that isn't one of them (the host's control socket's).
    /// None before the gateway runs.
    pub fn wait<T: Send + 'static>(&self, work: impl Future<Output = T> + Send + 'static) -> Option<T> {
        let runtime = self.runtime.lock().unwrap().clone()?;
        let (tx, rx) = std::sync::mpsc::channel();
        runtime.spawn(async move {
            let _ = tx.send(work.await);
        });
        rx.recv_timeout(Duration::from_secs(90)).ok()
    }

    pub fn has_runtime(&self) -> bool {
        self.runtime.lock().unwrap().is_some()
    }

    /// How this pool stands, for the pool that carries its accounts:
    /// the status agents read (no sign-ins), and for each account
    /// whether its sign-in is kept here and until when it lasts.
    pub fn hosted_status(&self) -> Value {
        let p = self.pool.lock().unwrap();
        let mut status = super::status_json(&p);
        let kept: Vec<Value> = p
            .saved
            .accounts
            .iter()
            .filter(|a| a.provider.is_served())
            .map(|a| {
                let c = p.saved.credentials.get(&a.id);
                json!({"id": a.id, "kept": c.is_some_and(|c| c.refresh.is_some()) && a.kept_on.is_none(), "kept_on": a.kept_on, "expires_at": c.and_then(|c| c.expires_at), "login": a.login})
            })
            .collect();
        status["sign_ins"] = Value::Array(kept);
        status["hosted"] = json!(self.is_hosted());
        status["version"] = json!(crate::host::VERSION);
        status["providers"] = json!(Provider::SERVED);
        status["redeems"] = json!(!p.saved.legacy_desktop_claims);
        // (Its being here says this host follows the desktop's "Never use
        // usage credits", `Carried::never_credits`.)
        status["never_credits"] = json!(p.saved.never_credits);
        status
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A moving account's sign-in, taken back from its old host, is handed
    /// to the host it moves to and to no other; a day later, or not kept
    /// for anyone, to whichever is carried to.
    #[test]
    fn a_moving_accounts_sign_in_goes_only_where_it_moves() {
        let mut a = crate::model::Account::new("a1".into(), "Work".into(), crate::model::Provider::Claude);
        let now = 1_000_000;
        a.kept_for = Some(("dest".into(), now - 60));
        assert!(handed_to(&a, true, "dest", now));
        assert!(!handed_to(&a, true, "third", now), "another host never gets it meanwhile");
        assert!(handed_to(&a, true, "third", now + 24 * 3600), "a day on, anyone's");
        a.kept_for = None;
        assert!(handed_to(&a, true, "third", now));
        assert!(!handed_to(&a, false, "dest", now), "nothing to keep without its refresh token");
        a.kept_on = Some("dest".into());
        assert!(!handed_to(&a, true, "dest", now), "kept on a host already");
    }

    fn credential(t: &str, expires: i64) -> Credential {
        Credential { access: t.into(), refresh: Some(format!("r-{t}")), expires_at: Some(expires), account_id: None }
    }

    /// A carrying of account `a` to "build" with `c` as its sign-in,
    /// numbered `login`, as `email`, for the host to keep.
    fn keep_this(c: Credential, login: i64, email: Option<&str>) -> Carried {
        Carried {
            from: "this computer".into(),
            you: "build".into(),
            accounts: vec![CarriedAccount {
                id: "a".into(),
                name: "Work".into(),
                provider: Provider::Claude,
                created: 1,
                enabled: true,
                email: email.map(str::to_owned),
                plan: None,
                org: None,
                separate: false,
                kept_on: Some("build".into()),
                credential: Some(c),
                login,
            }],
            host_claims: true,
            covered_providers: None,
            never_credits: Some(false),
        }
    }

    fn host_with(email: Option<&str>, c: Credential, login: i64) -> Arc<Shared> {
        let mut saved = crate::store::Saved::default();
        let mut a = Account::new("a".into(), "Work".into(), Provider::Claude);
        (a.email, a.login) = (email.map(str::to_owned), login);
        a.windows.push(crate::model::Window { name: "five_hour".into(), label: String::new(), used: 100.0, resets_at: Some(now() + 3600), models: vec![] });
        saved.accounts.push(a);
        saved.credentials.insert("a".into(), c);
        Shared::new(saved, None, crate::upstream::Upstreams::fake("http://127.0.0.1:9"), || {})
    }

    /// A sign-in made anew on the desktop replaces the host's, whatever
    /// each lasts and whichever side knows an email; another account's
    /// takes the old one's meters, email and plan with it; and the host says
    /// which sign-in it keeps. A replay of the one it has is never taken
    /// (Neon's and Astra's second reviews, 2026-11-28, #6 and #4).
    #[test]
    fn a_sign_in_made_anew_replaces_the_hosts_and_is_said_kept_as_itself() {
        let far = now() + 7200;
        // The host knew no email; B, with one, lasts less.
        let host = host_with(None, credential("a", far), 3);
        let status = host.carried(keep_this(credential("b", now() + 600), 5, Some("sam@example.com"))).unwrap();
        {
            let p = host.pool.lock().unwrap();
            assert_eq!(p.saved.credentials["a"].access, "b", "the sign-in made anew turned away by its expiry");
            let a = p.account("a").unwrap();
            assert_eq!((a.email.as_deref(), a.login, a.windows.len()), (Some("sam@example.com"), 5, 0), "the old account's meters or email kept");
        }
        assert!(kept_there(&status, "a", 5) && !kept_there(&status, "a", 3), "said kept as another sign-in than the one it has");
        // Signed in anew as one with no email, the host's knowing one.
        let host = host_with(Some("pat@example.com"), credential("a", far), 3);
        host.carried(keep_this(credential("c", now() + 600), 6, None)).unwrap();
        {
            let p = host.pool.lock().unwrap();
            let a = p.account("a").unwrap();
            assert_eq!((p.saved.credentials["a"].access.as_str(), a.email.as_deref(), a.windows.len()), ("c", None, 0), "the old account's kept");
        }
        // The same account signed in anew, lasting less: taken, its meters kept.
        let host = host_with(Some("pat@example.com"), credential("a", far), 3);
        host.carried(keep_this(credential("d", now() + 600), 7, Some("PAT@example.com"))).unwrap();
        {
            let p = host.pool.lock().unwrap();
            assert_eq!((p.saved.credentials["a"].access.as_str(), p.account("a").unwrap().windows.len()), ("d", 1));
        }
        // A replay of the sign-in it has (its number), lasting less: not taken.
        host.carried(keep_this(credential("old", now() + 60), 7, Some("pat@example.com"))).unwrap();
        assert_eq!(host.pool.lock().unwrap().saved.credentials["a"].access, "d", "a replay taken over the sign-in it has");
    }

    /// A carry of an Antigravity account signed in anew as itself keeps its
    /// refusals (of its quota at Google, not of a sign-in); another
    /// account carried into its place clears them (Opus's third review,
    /// #4; Astra's, #6).
    #[test]
    fn a_carry_of_the_same_account_keeps_its_refusals() {
        let host = || {
            let mut saved = crate::store::Saved::default();
            let mut a = Account::new("a".into(), "Work".into(), Provider::Antigravity);
            (a.email, a.login) = (Some("pat@example.com".into()), 3);
            a.cooldown_until = Some(now() + 86400);
            a.refuse_model("gemini-4-neon", now() + 2 * 86400);
            a.refuse_bucket("gemini-weekly", &["gemini".into()], Some(now() + 3 * 86400), now() + 3 * 86400);
            saved.accounts.push(a);
            saved.credentials.insert("a".into(), credential("a", now() + 3600));
            Shared::new(saved, None, crate::upstream::Upstreams::fake("http://127.0.0.1:9"), || {})
        };
        let agy = |c: Credential, email: &str| {
            let mut carry = keep_this(c, 7, Some(email));
            carry.accounts[0].provider = Provider::Antigravity;
            carry.covered_providers = Some(vec![Provider::Claude, Provider::Codex, Provider::Antigravity]);
            carry
        };
        let held = |s: &Shared| {
            let p = s.pool.lock().unwrap();
            let a = p.account("a").unwrap();
            (a.cooldown_until.is_some(), a.model_cooldowns.contains_key("gemini-4-neon"), a.bucket_refusals.contains_key("gemini-weekly"))
        };
        let same = host();
        same.carried(agy(credential("d", now() + 7200), "PAT@example.com")).unwrap();
        assert_eq!(same.pool.lock().unwrap().saved.credentials["a"].access, "d", "the sign-in made anew not taken");
        assert_eq!(held(&same), (true, true, true), "a carry of the same account cleared its refusals");
        let other = host();
        other.carried(agy(credential("e", now() + 7200), "sam@example.com")).unwrap();
        assert_eq!(other.pool.lock().unwrap().saved.credentials["a"].access, "e", "another account's sign-in not taken");
        assert_eq!(held(&other), (false, false, false), "another account carried in kept the old one's refusals");
    }

    /// A host whose vault can't be written says it keeps nothing a carry
    /// brought: the carry fails, the desktop keeps its own copy, and the
    /// sign-in isn't held here from memory alone (Astra's second review,
    /// 2026-11-28, #2: "kept" was said with the disk full).
    #[test]
    fn a_host_keeps_nothing_it_couldnt_write() {
        let scratch = tempfile::Builder::new().prefix("olo-pool-host-").tempdir_in("/var/tmp").unwrap();
        let blocked = scratch.path().join("vault");
        std::fs::write(&blocked, b"a file where its folder goes").unwrap();
        let store = crate::store::Store::with_key(blocked.join("pool.vault"), [7; 32]);
        let host = Shared::new(crate::store::Saved::default(), Some(store), crate::upstream::Upstreams::fake("http://127.0.0.1:9"), || {});
        assert!(host.carried(keep_this(credential("a", now() + 3600), 1, Some("pat@example.com"))).is_err(), "said kept with nothing written");
        let p = host.pool.lock().unwrap();
        assert!(p.saved.credentials.get("a").is_none_or(|c| c.refresh.is_none()), "kept from memory alone");
    }

    /// A store whose vault can't be written (a file where its folder
    /// goes), in `scratch`.
    fn blocked(scratch: &tempfile::TempDir) -> crate::store::Store {
        let blocked = scratch.path().join("vault");
        std::fs::write(&blocked, b"a file where its folder goes").unwrap();
        crate::store::Store::with_key(blocked.join("pool.vault"), [7; 32])
    }

    /// A carry the host couldn't keep leaves each row it would have had
    /// kept here whole, as it was (its email, plan and meters with its old
    /// sign-in, never the carried row's beside it), and usable again: never
    /// left waiting on a save that failed (Neon's and Astra's third
    /// reviews, 2026-11-29, #1 and #5).
    #[test]
    fn a_carry_the_host_couldnt_keep_leaves_its_rows_whole() {
        let scratch = tempfile::Builder::new().prefix("olo-pool-host-").tempdir_in("/var/tmp").unwrap();
        let mut saved = crate::store::Saved::default();
        let mut a = Account::new("a".into(), "Work".into(), Provider::Claude);
        (a.email, a.login) = (Some("pat@example.com".into()), 3);
        a.windows.push(crate::model::Window { name: "five_hour".into(), label: String::new(), used: 40.0, resets_at: Some(now() + 3600), models: vec![] });
        saved.accounts.push(a);
        saved.credentials.insert("a".into(), credential("a", now() + 3600));
        let host = Shared::new(saved, Some(blocked(&scratch)), crate::upstream::Upstreams::fake("http://127.0.0.1:9"), || {});
        assert!(host.carried(keep_this(credential("b", now() + 7200), 5, Some("sam@example.com"))).is_err(), "said kept with nothing written");
        let p = host.pool.lock().unwrap();
        assert_eq!(p.saved.credentials["a"].access, "a");
        let a = p.account("a").unwrap();
        assert_eq!((a.email.as_deref(), a.login, a.windows.len()), (Some("pat@example.com"), 3, 1), "the carried row kept beside the old sign-in");
        assert!(!p.unsaved.contains_key("a") && p.usable(a), "left waiting on a save that failed");
    }

    /// A sign-in given back is taken only from the host that keeps the
    /// account, as the sign-in asked for: one moved to another host
    /// meanwhile keeps that host's custody, renewable here or not; one
    /// given back as another sign-in is never put in. One that can't be
    /// kept here leaves the account as it was, still the host's (Neon's
    /// and Astra's third reviews, 2026-11-29, #2).
    #[test]
    fn a_sign_in_given_back_is_taken_only_from_its_keeper_and_kept() {
        let lent = || Credential { access: "lent".into(), refresh: None, expires_at: Some(now() + 600), account_id: None };
        let desktop_with = |kept_on: &str, store: Option<crate::store::Store>| {
            let mut saved = crate::store::Saved::default();
            let mut a = Account::new("a".into(), "Work".into(), Provider::Claude);
            (a.kept_on, a.login) = (Some(kept_on.into()), 3);
            saved.accounts.push(a);
            saved.credentials.insert("a".into(), lent());
            Shared::new(saved, store, crate::upstream::Upstreams::fake("http://127.0.0.1:9"), || {})
        };
        let custody = |s: &Shared| {
            let p = s.pool.lock().unwrap();
            (p.saved.credentials["a"].access.clone(), p.account("a").unwrap().kept_on.clone())
        };
        // Moved to "next" meanwhile: the old keeper's reply changes nothing.
        let desktop = desktop_with("next", None);
        let _ = desktop.took_back_from("build", "a", 3, Some(3), credential("hosts", now() + 7200), None);
        assert_eq!(custody(&desktop), ("lent".into(), Some("next".into())), "the old keeper's sign-in put over the new keeper's custody");
        // Given back as another sign-in than asked for: not put in.
        let desktop = desktop_with("build", None);
        let _ = desktop.took_back_from("build", "a", 3, Some(4), credential("other", now() + 7200), None);
        assert_eq!(custody(&desktop).0, "lent", "another sign-in than the one asked for put in");
        // Not kept here: still the host's, as it was.
        let scratch = tempfile::Builder::new().prefix("olo-pool-desktop-").tempdir_in("/var/tmp").unwrap();
        let desktop = desktop_with("build", Some(blocked(&scratch)));
        assert!(desktop.took_back_from("build", "a", 3, Some(3), credential("hosts", now() + 7200), None).is_err(), "said taken back with nothing kept");
        assert_eq!(custody(&desktop), ("lent".into(), Some("build".into())), "let go of the host's custody with nothing kept here");
    }

    /// A host gives a sign-in back only once it has given it up in its
    /// vault: one that can't be written keeps it here, as before, and
    /// says so (Neon's and Astra's third reviews, 2026-11-29, #2 and #4:
    /// "given back" with the disk full, and both kept it after a restart).
    #[tokio::test(flavor = "multi_thread")]
    async fn a_host_gives_back_only_what_it_gave_up() {
        let scratch = tempfile::Builder::new().prefix("olo-pool-host-").tempdir_in("/var/tmp").unwrap();
        let mut saved = crate::store::Saved::default();
        saved.accounts.push(Account::new("a".into(), "Work".into(), Provider::Claude));
        saved.credentials.insert("a".into(), credential("a", now() + 3600));
        let host = Shared::new(saved, Some(blocked(&scratch)), crate::upstream::Upstreams::fake("http://127.0.0.1:9"), || {});
        assert!(host.give_back("a", "this computer").await.is_err(), "given back with nothing given up");
        assert_eq!(host.pool.lock().unwrap().account("a").unwrap().kept_on, None, "said kept elsewhere with nothing written");
    }

    /// A sign-in taken back from the host that kept it is taken only as the
    /// sign-in it was asked for: one made anew here meanwhile keeps that one
    /// (Astra's second review, 2026-11-28, #18).
    #[test]
    fn a_sign_in_taken_back_never_goes_over_one_made_anew_here() {
        let mut saved = crate::store::Saved::default();
        let mut a = Account::new("a".into(), "Work".into(), Provider::Claude);
        (a.kept_on, a.login, a.email) = (Some("build".into()), 3, Some("pat@example.com".into()));
        saved.accounts.push(a);
        saved.credentials.insert("a".into(), Credential { access: "lent".into(), refresh: None, expires_at: Some(now() + 600), account_id: None });
        let desktop = Shared::new(saved, None, crate::upstream::Upstreams::fake("http://127.0.0.1:9"), || {});
        // Signed in anew here as the host's reply was on its way.
        desktop.reauth_as("a", credential("new", now() + 3600), super::super::SignedInAs { email: Some("sam@example.com".into()), plan: None, org: None, separate: false }).unwrap();
        desktop.took_back_from("build", "a", 3, Some(3), credential("hosts", now() + 7200), None).unwrap();
        let p = desktop.pool.lock().unwrap();
        assert_eq!(p.saved.credentials["a"].access, "new", "the host's older sign-in put over one made here since");
        assert_eq!((&p.account("a").unwrap().kept_on, &p.account("a").unwrap().reauth_pending_host), (&None, &None));
    }
}
