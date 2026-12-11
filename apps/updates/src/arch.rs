//! OS Updates on Arch and the systems made from it (CachyOS, …): pacman's
//! packages read natively by `olo_pacman`, into the same updates,
//! repositories and history the sections show on Fedora.
//!
//! - Checking fetches the repositories' lists into a copy of Olo's own
//!   (`olo_pacman::refresh`), never pacman's: a check never leaves the
//!   system half way to a partial upgrade.
//! - Updating, removing what nothing needs and cleaning the cache are
//!   pacman's own, as root through the helper (`helper::Pacman`); the
//!   review before each is pacman's too (`pacman -Sup`, `-Rsp`, as the
//!   person). Choosing some updates holds the others back (`--ignore`),
//!   which Arch calls a partial upgrade: the review says so.
//! - Repositories are pacman.conf's, shown as they are, in its order: Olo
//!   doesn't change them (Repositories ▸ Show File in Tracker opens the
//!   file that says them).
//! - History is pacman's log; it has no Undo (pacman keeps no way back
//!   but the package cache).
//! - Maintenance (care.rs): what CachyOS's own updater does after an
//!   update, which OS Updates does instead.
//!
//! A test's made-up Arch: `OLO_PACMAN_ROOT` (pacman.conf, databases and
//! log under it), `OLO_PACMAN` the pacman run for the review (and with
//! `OLO_UPDATES_HELPER=direct`, for the change).

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{OnceLock, atomic::AtomicBool},
    time::{Duration, SystemTime},
};

use olo_kit::{
    ClickEvent, Cx, Element, IntoElement as _, ParentElement as _, ScrollHandle, Styled as _, div, metrics as m, px, style, theme,
    widgets::{Button, Column, ColumnListView, ListModel, ScrollView, StringView},
};
use olo_pacman::{self as pac, care};
use olo_system::dnf;

use crate::{
    OsUpdates,
    updates::{field, heading, link, text},
    words,
};

/// How long the lists are taken as they are before a look at the mirrors.
const LISTS_KEPT: Duration = Duration::from_secs(3600);
/// How many versions of each installed package the cache keeps, as
/// `paccache` does.
pub const CACHE_KEEPS: usize = 3;

/// Whether this computer's packages are pacman's (or a test's made-up
/// Arch's: `OLO_PACMAN_ROOT`).
pub fn active() -> bool {
    static ACTIVE: OnceLock<bool> = OnceLock::new();
    *ACTIVE.get_or_init(|| std::env::var_os("OLO_PACMAN_ROOT").is_some() || (dnf::real() && pac::here()))
}

/// Whether this is the computer's own Arch, not a test's.
pub fn real() -> bool {
    std::env::var_os("OLO_PACMAN_ROOT").is_none()
}

/// Where pacman.conf and the rest are ("/", or a test's).
pub fn root() -> PathBuf {
    std::env::var_os("OLO_PACMAN_ROOT").map_or_else(|| PathBuf::from("/"), PathBuf::from)
}

/// Whether this program may change packages: a test's always; the
/// computer's only from the person's own session at it.
pub fn may_change() -> bool {
    !real() || olo_system::env::at_the_computer()
}

/// pacman, as the review runs it.
fn program() -> PathBuf {
    std::env::var_os("OLO_PACMAN").map_or_else(|| PathBuf::from("/usr/bin/pacman"), PathBuf::from)
}

/// Olo's copy of pacman's databases, for this root.
pub fn copy_dir() -> PathBuf {
    copy_dir_of(&root())
}

fn copy_dir_of(root: &Path) -> PathBuf {
    if root == Path::new("/") { pac::refresh::copy_dir() } else { root.join("var/lib/olo-pacman") }
}

/// The system's name, as /etc/os-release says it ("CachyOS").
pub fn system_name() -> String {
    let text = std::fs::read_to_string(root().join("etc/os-release")).unwrap_or_default();
    text.lines().find_map(|l| l.strip_prefix("NAME=")).map(|v| v.trim_matches('"').to_owned()).filter(|n| !n.is_empty()).unwrap_or_else(|| "Arch Linux".into())
}

/// What a load read of Arch's, kept for the details and Maintenance.
pub struct Arch {
    pub config: pac::Config,
    /// What the repositories have, each package from the first that has it.
    pub available: HashMap<String, pac::Package>,
    pub care: Care,
}

/// What follows an update (Maintenance).
pub struct Care {
    /// Arch's news, newest first; or why it couldn't be read.
    pub news: Result<Vec<care::News>, String>,
    /// When the system was last updated whole (`pacman -Syu`), Unix time.
    pub last_update: i64,
    pub pacnew: Vec<care::Pacnew>,
    pub orphans: Vec<pac::Package>,
    /// What can go from the cache.
    pub cache: Vec<care::Cached>,
    pub kernel_replaced: bool,
    /// Whether CachyOS's updater still checks on its own (its timer).
    pub cachy_timer: bool,
}

impl Care {
    /// The news since the last whole update.
    pub fn unread_news(&self) -> Vec<&care::News> {
        self.news.as_ref().map(|n| n.iter().filter(|n| n.time().unwrap_or(0) > self.last_update).collect()).unwrap_or_default()
    }
}

/// CachyOS's updater's timer (its checks and notices).
pub const CACHY_TIMER: &str = "arch-update.timer";

/// Read everything (fetching the lists when `fresh`, or once they're an
/// hour old): the updates, repositories, history and what Maintenance
/// shows.
pub fn load(fresh: bool, progress: &mut dyn FnMut(String, Option<f32>)) -> Result<(dnf::Updates, Vec<dnf::Repo>, Vec<dnf::Transaction>, Arch), String> {
    let root = root();
    let Read { config, copy, installed, lists, updates } = read(fresh, progress)?;
    let repos = repos(&config, &copy, &lists);
    let log = std::fs::read_to_string(&config.log_file).unwrap_or_default();
    let done = pac::history::read(&log);
    let last_update = done.iter().rev().find(|t| t.status == "Ok" && is_full_update(&t.command)).map_or(0, |t| t.end);
    let history: Vec<dnf::Transaction> = done.into_iter().rev().take(500).map(transaction).collect();
    progress(olo_kit::words::tr("Reading Arch’s news…").into(), None);
    let mut available: HashMap<String, pac::Package> = HashMap::new();
    for (_, ps) in &lists {
        for p in ps {
            available.entry(p.name.clone()).or_insert_with(|| p.clone());
        }
    }
    let care = Care {
        news: news(fresh, &copy),
        last_update,
        pacnew: care::pacnew(&root, &config.db_path),
        orphans: care::orphans(&installed),
        cache: care::cache_to_clean(&config.cache_dirs, &installed, CACHE_KEEPS),
        kernel_replaced: real() && care::kernel_replaced(&root),
        cachy_timer: real() && olo_system::systemd::user_unit_enabled(CACHY_TIMER).unwrap_or(false),
    };
    Ok((updates, repos, history, Arch { config, available, care }))
}

/// What pacman has and the lists offer, read for the updates.
struct Read {
    config: pac::Config,
    /// Olo's copy of the lists.
    copy: PathBuf,
    installed: Vec<pac::Package>,
    lists: Vec<(String, Vec<pac::Package>)>,
    /// With what Arch's security tracker says they fix.
    updates: dnf::Updates,
}

/// Arch's security tracker, as last fetched, in Olo's copy of the lists.
const SECURITY: &str = "security.json";

/// A group of the tracker's as the advisory an update shows ("AVG-2843"),
/// its severity in Arch's words (Critical, High, Medium, Low).
fn advisory(g: &pac::security::Group) -> dnf::Advisory {
    let page = |id: &str| format!("https://security.archlinux.org/{id}");
    let what = if g.kind.is_empty() || g.kind == "unknown" { olo_kit::words::tr("A security problem").to_owned() } else { capitalised(&g.kind) };
    let mut references: Vec<dnf::Reference> = g.issues.iter().map(|cve| dnf::Reference { kind: "cve".into(), id: cve.clone(), title: String::new(), url: page(cve) }).collect();
    references.extend(g.advisories.iter().map(|asa| dnf::Reference { kind: "self".into(), id: asa.clone(), title: String::new(), url: page(asa) }));
    dnf::Advisory {
        id: g.name.clone(),
        title: olo_kit::tr!("{} in {}", what, g.packages.join(", ")),
        kind: "security".into(),
        severity: if g.severity == "Unknown" { String::new() } else { g.severity.clone() },
        status: g.status.clone(),
        description: olo_kit::tr!("Arch’s security tracker lists {} as affected and {} as the fix.", g.affected, g.fixed.clone().unwrap_or_default()),
        issued: 0,
        references,
        packages: g.packages.clone(),
    }
}

fn capitalised(text: &str) -> String {
    let mut c = text.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

/// pacman.conf read, the lists fetched into Olo's copy (when `fresh`, or
/// once they're an hour old), and the updates they offer.
fn read(fresh: bool, progress: &mut dyn FnMut(String, Option<f32>)) -> Result<Read, String> {
    let root = root();
    let config = pac::Config::read(&root).map_err(|e| olo_kit::tr!("pacman’s settings (/etc/pacman.conf) can’t be read: {}", e))?;
    let copy = copy_dir();
    // (When the mirrors were last asked: a list they had no newer of stays
    // a link to pacman's, so the lists' own times can't say.)
    let checked = copy.join("checked");
    let old = std::fs::metadata(&checked).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_none_or(|age| age > LISTS_KEPT);
    if fresh || old {
        let n = config.repos.len().max(1);
        let mut at = 0usize;
        let stop = AtomicBool::new(false);
        let r = pac::refresh(
            &config,
            &copy,
            &mut |p| match p {
                pac::refresh::Progress::Fetching { repo, done, total } => {
                    let part = total.map_or(0.0, |t| done as f32 / t.max(1) as f32);
                    progress(olo_kit::tr!("Fetching {}…", repo), Some((at as f32 + part) / n as f32));
                }
                pac::refresh::Progress::Done { .. } => at += 1,
                pac::refresh::Progress::Failed { repo, why } => {
                    at += 1;
                    tracing::info!("{repo}'s list couldn't be fetched: {why}");
                }
            },
            &stop,
        );
        match r {
            Ok(()) => {
                let _ = std::fs::write(&checked, b"");
            }
            Err(e) => tracing::warn!("the lists couldn't be fetched into {}: {e}", copy.display()),
        }
        // Arch's security tracker, with the lists (kept where it can't be
        // fetched: what it said last).
        if real() {
            progress(olo_kit::words::tr("Fetching Arch’s security advisories…").into(), None);
            match crate::repos::fetch(pac::security::FEED).and_then(|t| pac::security::parse(&t).map(|_| t)) {
                Ok(text) => {
                    let _ = std::fs::write(copy.join(SECURITY), text);
                }
                Err(e) => tracing::info!("Arch's security tracker couldn't be read: {e}"),
            }
        }
    } else if let Err(e) = pac::refresh::prepare(&config, &copy) {
        tracing::warn!("{}: {e}", copy.display());
    }
    progress(olo_kit::words::tr("Reading the updates…").into(), None);
    let installed = pac::local(&config.db_path).map_err(|e| olo_kit::tr!("The installed packages can’t be read: {}", e))?;
    let (lists, problems) = pac::repos(&config, &copy);
    for p in &problems {
        tracing::info!("a repository's list couldn't be read: {p}");
    }
    let updates = updates_here(&config, &copy, &installed, &lists);
    Ok(Read { config, copy, installed, lists, updates })
}

/// The updates, each with what Arch's security tracker (as last fetched
/// into the copy) says it fixes; by name.
fn updates_here(config: &pac::Config, copy: &Path, installed: &[pac::Package], lists: &[(String, Vec<pac::Package>)]) -> dnf::Updates {
    let groups = std::fs::read_to_string(copy.join(SECURITY)).ok().and_then(|t| pac::security::parse(&t).ok()).unwrap_or_default();
    let mut advisories = HashMap::new();
    let mut ups: Vec<dnf::Update> = pac::updates(config, installed, lists)
        .iter()
        .map(|u| {
            let fixes = pac::security::fixed_by(&groups, &u.new.name, &u.installed.version, &u.new.version);
            for g in &fixes {
                advisories.entry(g.name.clone()).or_insert_with(|| advisory(g));
            }
            // (Most severe first, as dnf has them.)
            let mut ids: Vec<&pac::security::Group> = fixes;
            ids.sort_by_key(|g| crate::words::severity_rank(&g.severity));
            dnf::Update { installed: package(&u.installed, true), new: package(&u.new, false), advisories: ids.iter().map(|g| g.name.clone()).collect() }
        })
        .collect();
    ups.sort_by(|a, b| a.new.name.cmp(&b.new.name));
    dnf::Updates { updates: ups, advisories }
}

/// The updates waiting, the lists fetched afresh where they're an hour
/// old (the check in the background: nothing else read).
pub fn waiting() -> Result<dnf::Updates, String> {
    read(false, &mut |_, _| {}).map(|r| r.updates)
}

/// Whether a command pacman logged updated the whole system.
fn is_full_update(command: &str) -> bool {
    command.split_whitespace().any(|w| w.starts_with("-S") && w.contains('u') && !w.starts_with("--")) || command.contains("--sysupgrade")
}

/// Arch's news: the copy's, unless it's an hour old or `fresh`; Err (why)
/// when it can't be had.
fn news(fresh: bool, copy: &Path) -> Result<Vec<care::News>, String> {
    let kept = copy.join("news.xml");
    let young = std::fs::metadata(&kept).and_then(|m| m.modified()).ok().and_then(|t| SystemTime::now().duration_since(t).ok()).is_some_and(|a| a < LISTS_KEPT);
    if !real() || (young && !fresh) {
        return std::fs::read_to_string(&kept).map(|t| care::parse_news(&t)).map_err(|e| e.to_string());
    }
    match crate::repos::fetch(pac::care::NEWS_FEED) {
        Ok(text) => {
            let _ = std::fs::write(&kept, &text);
            Ok(care::parse_news(&text))
        }
        Err(e) => std::fs::read_to_string(&kept).map(|t| care::parse_news(&t)).map_err(|_| e),
    }
}

/// A pacman package, as the sections show one.
fn package(p: &pac::Package, installed: bool) -> dnf::Package {
    let (epoch, rest) = match p.version.split_once(':') {
        Some((e, r)) if e.chars().all(|c| c.is_ascii_digit()) => (e.to_owned(), r),
        _ => (String::new(), p.version.as_str()),
    };
    let (version, release) = rest.rsplit_once('-').map_or((rest.to_owned(), String::new()), |(v, r)| (v.to_owned(), r.to_owned()));
    dnf::Package {
        name: p.name.clone(),
        epoch,
        version,
        release,
        arch: p.arch.clone(),
        repo_id: if installed { "@System".into() } else { p.repo.clone() },
        is_installed: installed,
        install_size: p.isize,
        download_size: p.csize,
        buildtime: p.build_date,
        install_time: p.install_date,
        sourcerpm: p.base.clone(),
        summary: p.desc.clone(),
        description: p.desc.clone(),
        url: p.url.clone(),
        license: p.licenses.join(" AND "),
        vendor: p.packager.clone(),
        evr: p.version.clone(),
        nevra: format!("{}-{}.{}", p.name, p.version, p.arch),
        full_nevra: format!("{}-{}.{}", p.name, p.version, p.arch),
        reason: if installed { if p.dependency { "Dependency" } else { "User" }.into() } else { String::new() },
        ..Default::default()
    }
}

/// pacman.conf's repositories, in its order (its first is looked in
/// first), as the Repositories section shows them.
fn repos(config: &pac::Config, copy: &Path, lists: &[(String, Vec<pac::Package>)]) -> Vec<dnf::Repo> {
    let when = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs() as i64);
    config
        .repos
        .iter()
        .enumerate()
        .map(|(i, r)| {
            let packages = lists.iter().find(|(n, _)| *n == r.name).map(|(_, ps)| ps.as_slice()).unwrap_or_default();
            let ours = pac::Config::list_path(copy, &r.name);
            let theirs = pac::Config::list_path(&config.db_path, &r.name);
            let conf = root().join("etc/pacman.conf");
            dnf::Repo {
                id: r.name.clone(),
                name: r.name.clone(),
                enabled: true,
                priority: i as i64 + 1,
                baseurl: r.servers.clone(),
                mirrorlist: if r.file != conf { r.file.display().to_string() } else { String::new() },
                repofile: conf.display().to_string(),
                updated: when(&theirs),
                cache_updated: when(&ours),
                size: packages.iter().map(|p| p.csize).sum(),
                pkgs: packages.len() as u64,
                available_pkgs: packages.len() as u64,
                kind: "available".into(),
                ..Default::default()
            }
        })
        .collect()
}

/// A pacman transaction, as the History section shows one.
fn transaction(t: pac::history::Transaction) -> dnf::Transaction {
    let mut out = dnf::Transaction { id: t.id, start: t.start, end: t.end, user_id: -1, description: t.command, status: t.status, ..Default::default() };
    for c in t.changes {
        let change = dnf::Change2 { name: c.name, evr: c.to, original_evr: c.from, action: c.action.clone(), ..Default::default() };
        match c.action.as_str() {
            "installed" => out.installed.push(change),
            "upgraded" => out.upgraded.push(change),
            "downgraded" => out.downgraded.push(change),
            "reinstalled" => out.reinstalled.push(change),
            _ => out.removed.push(change),
        }
    }
    out
}

impl Arch {
    /// What an update's details add: what it needs, provides, replaces
    /// and conflicts with (pacman's packages carry no changelog).
    pub fn details(&self, name: &str) -> dnf::Details {
        let Some(p) = self.available.get(name) else { return dnf::Details::default() };
        dnf::Details {
            description: p.desc.clone(),
            url: p.url.clone(),
            license: p.licenses.join(" AND "),
            requires: p.depends.clone(),
            provides: p.provides.clone(),
            obsoletes: p.replaces.clone(),
            conflicts: p.conflicts.clone(),
            recommends: p.optdepends.clone(),
            ..Default::default()
        }
    }
}

/// Arch's own repositories.
const ARCH_REPOS: [&str; 7] = ["core", "extra", "multilib", "core-testing", "extra-testing", "multilib-testing", "gnome-unstable"];

/// Where a package's packaging is: Arch's (`Some(true)`), CachyOS's own
/// (`Some(false)`), or neither. CachyOS's rebuilds of Arch's packages
/// for newer processors have a release with a dot (`2.4.72-1.1` of
/// Arch's `2.4.72-1`) and Arch's packaging.
fn packaging(p: &dnf::Package) -> Option<bool> {
    let cachyos = p.repo_id.starts_with("cachyos");
    if ARCH_REPOS.contains(&p.repo_id.as_str()) || (cachyos && p.release.contains('.')) {
        Some(true)
    } else if cachyos {
        Some(false)
    } else {
        None
    }
}

/// Where to read about a package: its page on archlinux.org (an Arch
/// repository's), and its packaging's whole history.
pub fn package_links(p: &dnf::Package) -> Vec<(String, String)> {
    let base = if p.sourcerpm.is_empty() { &p.name } else { &p.sourcerpm };
    let mut links = Vec::new();
    if ARCH_REPOS.contains(&p.repo_id.as_str()) {
        links.push((olo_kit::words::tr("Its page on archlinux.org").into(), format!("https://archlinux.org/packages/{}/{}/{}/", p.repo_id, p.arch, p.name)));
    }
    match packaging(p) {
        Some(true) => links.push((olo_kit::words::tr("Its packaging’s whole history").into(), format!("https://gitlab.archlinux.org/archlinux/packaging/packages/{base}/-/commits/main"))),
        Some(false) => links.push((olo_kit::words::tr("Its packaging’s whole history").into(), format!("https://github.com/CachyOS/CachyOS-PKGBUILDS/commits/master/{base}"))),
        None => {}
    }
    links
}

/// What changed in `p`'s packaging, newest first. Arch's packages, and
/// CachyOS's rebuilds of them for newer processors (a release with a dot:
/// `2.4.72-1.1` of Arch's `2.4.72-1`), have Arch's history on its GitLab;
/// CachyOS's own packaging (in its repositories, a release of its own:
/// `bash 5.3.20-3`) has CachyOS's, on GitHub. Another repository's:
/// none.
pub fn changelog(p: &dnf::Package) -> Result<Vec<dnf::Change>, String> {
    let base = if p.sourcerpm.is_empty() { &p.name } else { &p.sourcerpm };
    let commits = match packaging(p) {
        Some(true) => pac::changes::read_arch(&crate::repos::fetch(&pac::changes::arch_commits(base))?)?,
        Some(false) => pac::changes::read_cachyos(&crate::repos::fetch(&pac::changes::cachyos_commits(base))?)?,
        None => return Ok(Vec::new()),
    };
    Ok(commits.into_iter().map(|c| dnf::Change { when: c.when, author: c.author, text: c.text }).collect())
}

/// The commits of `changelog` (newest first) made since `installed`:
/// those before the one that released it (Arch's `upgpkg: 1:4.1.0-2`,
/// committed after it was built; a CachyOS rebuild's `-2.1` is Arch's
/// `-2`), else those after it was built.
pub fn new_commits<'a>(changelog: &'a [dnf::Change], installed: &dnf::Package) -> Vec<&'a dnf::Change> {
    let release = installed.release.split_once('.').map_or(installed.release.as_str(), |(r, _)| r);
    let mut v = installed.clone();
    v.release = release.to_owned();
    let mark = format!("upgpkg: {}", version(&v));
    let released = |c: &dnf::Change| c.text.lines().next().is_some_and(|l| l == mark || l.starts_with(&format!("{mark}:")) || l.starts_with(&format!("{mark} ")));
    match changelog.iter().position(released) {
        Some(i) => changelog[..i].iter().collect(),
        None => changelog.iter().filter(|c| installed.buildtime == 0 || c.when > installed.buildtime).collect(),
    }
}

/// The files in pacman's cache that put back what transaction `t` changed:
/// each package it updated (or downgraded) at the version it had before,
/// each it removed. Err: why it can't be undone (one of them isn't kept
/// any more; it only installed packages).
pub fn undo_files(t: &dnf::Transaction, config: &pac::Config) -> Result<Vec<PathBuf>, String> {
    let kept = pac::care::cached(&config.cache_dirs);
    let wanted: Vec<(&str, &str)> = t
        .upgraded
        .iter()
        .chain(&t.downgraded)
        .map(|c| (c.name.as_str(), c.original_evr.as_str()))
        .chain(t.removed.iter().map(|c| (c.name.as_str(), c.evr.as_str())))
        .filter(|(_, v)| !v.is_empty())
        .collect();
    if wanted.is_empty() {
        return Err(olo_kit::words::tr("It only installed packages: nothing older to put back.").into());
    }
    let mut files = Vec::new();
    for (name, version) in wanted {
        match kept.get(&(name.to_owned(), version.to_owned())) {
            Some(f) => files.push(f.clone()),
            None => return Err(olo_kit::tr!("{} {} isn’t in pacman’s cache any more.", name, version)),
        }
    }
    Ok(files)
}

/// The files in pacman's cache of what's installed of `packages`, to
/// reinstall. Err: one that isn't kept.
pub fn reinstall_files(packages: &[&dnf::Package], config: &pac::Config) -> Result<Vec<PathBuf>, String> {
    let kept = pac::care::cached(&config.cache_dirs);
    packages
        .iter()
        .map(|p| {
            let v = version(p);
            kept.get(&(p.name.clone(), v.clone())).cloned().ok_or_else(|| olo_kit::tr!("{} {} isn’t in pacman’s cache, so it can’t be reinstalled.", p.name, v))
        })
        .collect()
}

/// A package's version as pacman writes it: `1:6.8.4-1.1`, `5.3.20-3`.
pub fn version(p: &dnf::Package) -> String {
    if p.epoch.is_empty() || p.epoch == "0" { format!("{}-{}", p.version, p.release) } else { format!("{}:{}-{}", p.epoch, p.version, p.release) }
}

/// What the review works out, by pacman: everything but `held` updated
/// (or, `removing`, those taken away), as the review's items.
/// With `files` (of pacman's cache), what installing them does instead.
pub fn resolve(held: &[String], removing: &[String], files: &[PathBuf]) -> Result<dnf::Resolved, String> {
    resolve_under(&root(), &program(), held, removing, files)
}

/// [`resolve`] for the Arch under `root`, worked out by `program`.
fn resolve_under(root: &Path, program: &Path, held: &[String], removing: &[String], files: &[PathBuf]) -> Result<dnf::Resolved, String> {
    let config = pac::Config::read(root).map_err(|e| format!("pacman.conf: {e}"))?;
    let copy = copy_dir_of(root);
    let db = if removing.is_empty() && files.is_empty() { copy } else { config.db_path.clone() };
    let conf = root.join("etc/pacman.conf");
    let plan = if files.is_empty() { pac::run::plan(program, &conf, &db, held, removing) } else { pac::run::plan_files(program, &conf, &db, files) }
        .map_err(|e| olo_kit::tr!("pacman couldn’t be asked: {}", e))?;
    let installed: HashMap<String, pac::Package> = pac::local(&config.db_path).unwrap_or_default().into_iter().map(|p| (p.name.clone(), p)).collect();
    // (Each new package's installed size and the rest from the lists:
    // pacman prints only what it downloads.)
    let mut listed: HashMap<(String, String), pac::Package> = HashMap::new();
    // (A file of the cache says its own: pacman says its repository is
    // "local", and its size the file's, nothing downloaded.)
    let mut kept: HashMap<String, pac::Package> = files.iter().filter_map(|f| pac::package_info(f).ok()).map(|p| (p.name.clone(), p)).collect();
    if removing.is_empty() && files.is_empty() {
        for (repo, ps) in pac::repos(&config, &db).0 {
            for p in ps {
                listed.insert((repo.clone(), p.name.clone()), p);
            }
        }
    }
    // What the update takes away, replaced by one of its packages (that
    // package's `replaces` naming one installed): pacman does it without
    // a word under `--noconfirm` and prints only what it adds, but its log
    // says it removed them.
    let mut replaced: Vec<&pac::Package> = Vec::new();
    for t in &plan.targets {
        let Some(new) = listed.get(&(t.repo.clone(), t.name.clone())) else { continue };
        for r in &new.replaces {
            let name = pac::dep_name(r);
            if let Some(o) = installed.get(name)
                && !plan.targets.iter().any(|t| t.name == name)
                && !replaced.iter().any(|p| p.name == name)
            {
                replaced.push(o);
            }
        }
    }
    let mut items = Vec::new();
    for o in replaced {
        items.push(dnf::Item { object: "Package".into(), action: "Remove".into(), reason: "Obsoleted".into(), package: package(o, true), group: None, replaces: Vec::new() });
    }
    for t in &plan.targets {
        let old = installed.get(&t.name);
        let action = match old {
            _ if !removing.is_empty() => "Remove",
            Some(o) if !files.is_empty() => match pac::vercmp(&t.version, &o.version) {
                std::cmp::Ordering::Less => "Downgrade",
                std::cmp::Ordering::Equal => "Reinstall",
                std::cmp::Ordering::Greater => "Upgrade",
            },
            Some(_) => "Upgrade",
            None => "Install",
        };
        let mut new = listed.remove(&(t.repo.clone(), t.name.clone())).unwrap_or_else(|| pac::Package { name: t.name.clone(), version: t.version.clone(), repo: t.repo.clone(), ..Default::default() });
        new.csize = t.size;
        if let Some(k) = kept.remove(&t.name) {
            new = pac::Package { repo: olo_kit::words::tr("cache").into(), csize: 0, ..k };
        }
        if let Some(o) = old {
            if action == "Remove" {
                new = o.clone();
            } else {
                items.push(dnf::Item { object: "Package".into(), action: "Replaced".into(), reason: String::new(), package: package(o, true), group: None, replaces: Vec::new() });
            }
        }
        // (Every update is asked for; what's new comes as another needs it
        // (but a file of the cache is asked for); what goes with a removal,
        // as nothing else needs it.)
        let reason = match action {
            "Remove" if removing.contains(&t.name) => "User",
            "Remove" => "Clean",
            "Install" if files.is_empty() => "Dependency",
            _ => "User",
        };
        let mut p = package(&new, action == "Remove");
        if action == "Remove" {
            p.repo_id = "@System".into();
        }
        items.push(dnf::Item { object: "Package".into(), action: action.into(), reason: reason.into(), package: p, group: None, replaces: Vec::new() });
    }
    Ok(dnf::Resolved { items, result: if plan.ok { u32::from(!plan.problems.is_empty()) } else { 2 }, problems: plan.problems })
}

/// Packages that need the computer started again: the kernel, its
/// modules and firmware, the C library, systemd, microcode.
pub fn needs_restart(name: &str) -> bool {
    name.starts_with("linux") || name.starts_with("nvidia") || name.ends_with("-ucode") || matches!(name, "glibc" | "systemd" | "systemd-libs" | "dbus" | "dbus-broker" | "mesa")
}

// The Repositories section, read-only.

#[derive(Clone)]
pub enum Msg {
    Selected,
}

pub struct Repos {
    list: ListModel,
    pub selected: Option<String>,
    scroll: ScrollHandle,
}

impl Default for Repos {
    fn default() -> Repos {
        Repos { list: ListModel::new(false), selected: None, scroll: ScrollHandle::new() }
    }
}

impl Repos {
    pub fn took(&mut self, repos: &[dnf::Repo]) {
        let row = self.selected.as_ref().and_then(|id| repos.iter().position(|r| r.id == *id));
        let mut st = self.list.state_mut();
        st.selected.clear();
        if let Some(r) = row {
            st.select(r);
        }
    }
}

pub fn message(app: &mut OsUpdates, msg: Msg, _cx: &mut Cx<OsUpdates>) {
    match msg {
        Msg::Selected => {
            let row = app.ar.list.state().single();
            app.ar.selected = row.and_then(|r| app.repos.get(r)).map(|r| r.id.clone());
        }
    }
}

/// Open pacman.conf (or a repository's mirror list) in Tracker.
pub fn show_file(app: &OsUpdates) {
    let file = app
        .ar
        .selected
        .as_ref()
        .and_then(|id| app.repos.iter().find(|r| r.id == *id))
        .map_or_else(|| root().join("etc/pacman.conf"), |r| PathBuf::from(if r.mirrorlist.is_empty() { &r.repofile } else { &r.mirrorlist }));
    if let Err(e) = olo_kit::tracker::open(&file) {
        tracing::warn!("open {} in Tracker: {e}", file.display());
    }
}

pub fn repos_body(app: &mut OsUpdates, cx: &mut Cx<OsUpdates>) -> Element {
    let head = StringView::new(if app.read() { olo_kit::tr!("{} repositories, searched in this order, as /etc/pacman.conf lists them.", app.repos.len()) } else { String::new() }).dim(true).wrap(true);
    let columns: Rc<[Column]> =
        Rc::from(vec![Column::new("Order", 48.0).right(), Column::new("Name", 200.0), Column::new("Packages", 72.0).right(), Column::new("Fetched", 120.0), Column::new("Mirror List", 200.0)]);
    let n = app.repos.len();
    let list = ColumnListView::new(cx, "repos-list", &app.ar.list, columns, n, |v: &OsUpdates, cell, g| {
        let Some(r) = v.repos.get(cell.row) else { return };
        let s = match cell.column {
            0 => r.priority.to_string(),
            1 => r.name.clone(),
            2 => r.available_pkgs.to_string(),
            3 => {
                if r.cache_updated > 0 {
                    words::ago(r.cache_updated)
                } else {
                    String::new()
                }
            }
            _ => r.mirrorlist.rsplit('/').next().unwrap_or_default().to_owned(),
        };
        cell.text(g, s);
    })
    .empty_text("pacman.conf names no repositories.")
    .on_select(cx.listener(|v: &mut OsUpdates, _: &(), cx| {
        message(v, Msg::Selected, cx);
        cx.invalidate();
    }))
    .into_element();
    let foot = div()
        .flex()
        .items_center()
        .gap(px(m::SPACING))
        .child(Button::new("Show File in Tracker").id("repo-file").on_click(cx.listener(|v: &mut OsUpdates, _: &ClickEvent, _| show_file(v))))
        .child(div().flex_1().min_w_0().child(app.status(cx)));
    let at = app.details_at(cx);
    div().size_full().flex().flex_col().gap(px(m::SPACING)).child(head).child(crate::list_and_details(at, list, || repo_details(app, cx))).child(foot).into_element()
}

fn repo_details(app: &mut OsUpdates, cx: &mut Cx<OsUpdates>) -> Element {
    let p = theme::palette();
    let content: Element = match app.ar.selected.as_ref().and_then(|id| app.repos.iter().find(|r| r.id == *id)).cloned() {
        None => StringView::new("Select a repository to see where its packages come from.").dim(true).wrap(true).into_element(),
        Some(r) => {
            let mut col = div().flex().flex_col().gap(px(m::TIGHT));
            col = col.child(StringView::new(r.name.clone()).bold(true).size(style::TITLE_SIZE).height(style::line_row(style::TITLE_SIZE)).wrap(true));
            col = col.child(field("Order", text(olo_kit::tr!("{} of {} (a package in two repositories comes from the earlier one)", r.priority, app.repos.len()))));
            col = col.child(field("Packages", text(format!("{} ({})", r.available_pkgs, dnf::size_words(r.size)))));
            if r.updated > 0 {
                col = col.child(field("pacman’s list", text(olo_kit::tr!("fetched {}", words::ago(r.updated)))));
            }
            if r.cache_updated > 0 {
                col = col.child(field("Checked", text(words::ago(r.cache_updated))));
            }
            col = col.child(heading(if r.baseurl.len() == 1 { "Server" } else { "Servers, in the order tried" }));
            let shown = 8;
            for u in r.baseurl.iter().take(shown) {
                col = col.child(if u.starts_with("http") { link(u.clone(), u.clone()) } else { text(u.clone()) });
            }
            if r.baseurl.len() > shown {
                col = col.child(StringView::new(olo_kit::tr!("and {} more", r.baseurl.len() - shown)).dim(true));
            }
            col = col.child(heading("Said In"));
            if !r.mirrorlist.is_empty() {
                col = col.child(field("Mirror list", text(r.mirrorlist.clone())));
            }
            col = col.child(field("Settings", text(r.repofile.clone())));
            col.into_element()
        }
    };
    let inner = div().w_full().p(px(m::SPACING)).child(content);
    crate::well(cx, p.document_background, ScrollView::new(&app.ar.scroll).border(false).auto_hide(true).background(p.document_background).child(inner))
}

/// `olo-updates --list` on Arch: the updates from Olo's copy of the lists
/// (or pacman's), with no fetching.
pub fn list() -> std::process::ExitCode {
    let root = root();
    let config = match pac::Config::read(&root) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("olo-updates: pacman.conf: {e}");
            return std::process::ExitCode::FAILURE;
        }
    };
    let copy = copy_dir();
    let _ = pac::refresh::prepare(&config, &copy);
    let installed = pac::local(&config.db_path).unwrap_or_default();
    let (lists, _) = pac::repos(&config, &copy);
    println!("{}", serde_json::to_string_pretty(&crate::listed(&updates_here(&config, &copy, &installed, &lists))).unwrap_or_default());
    std::process::ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The review lists what the update takes away: an installed package
    /// another of its packages replaces. pacman 7 prints only what it adds
    /// (this stand-in prints what it printed for this root) and replaces
    /// without asking under `--noconfirm`, yet removes it; Done then said
    /// fewer changes than pacman's log had.
    #[test]
    fn a_replaced_package_is_reviewed_as_removed() {
        let root = PathBuf::from(format!("/var/tmp/olo-updates-replaced-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let w = |p: &str, t: &[u8]| {
            let p = root.join(p);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, t).unwrap();
        };
        w("etc/pacman.conf", format!("[options]\nArchitecture = auto\n\n[core]\nServer = file://{0}/repo\n", root.display()).as_bytes());
        w("var/lib/pacman/local/ALPM_DB_VERSION", b"9\n");
        for (name, version) in [("pipewire-media-session", "1:0.4.2-3"), ("nano", "8.6-1")] {
            w(&format!("var/lib/pacman/local/{name}-{version}/desc"), format!("%NAME%\n{name}\n\n%VERSION%\n{version}\n\n%ARCH%\nx86_64\n\n").as_bytes());
        }
        // The copy's list, as `refresh` keeps it: a tar of each package's desc.
        let mut list = tar::Builder::new(Vec::new());
        for (name, version, extra) in [("wireplumber", "0.5.12-1", "%REPLACES%\npipewire-media-session\n\n"), ("nano", "8.7-1", "")] {
            let desc = format!("%FILENAME%\n{name}-{version}-x86_64.pkg.tar.zst\n\n%NAME%\n{name}\n\n%VERSION%\n{version}\n\n%ARCH%\nx86_64\n\n{extra}");
            let mut h = tar::Header::new_gnu();
            h.set_size(desc.len() as u64);
            h.set_mode(0o644);
            h.set_cksum();
            list.append_data(&mut h, format!("{name}-{version}/desc"), desc.as_bytes()).unwrap();
        }
        w("var/lib/olo-pacman/sync/core.db", &list.into_inner().unwrap());
        w("pacman", b"#!/bin/sh\necho 'nano|8.7-1|core|610000'\necho 'wireplumber|0.5.12-1|core|412000'\n");
        std::fs::set_permissions(root.join("pacman"), std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        let r = resolve_under(&root, &root.join("pacman"), &[], &[], &[]).unwrap();
        let shown: Vec<(&str, &str, &str)> = r.items.iter().filter(|i| i.action != "Replaced").map(|i| (i.action.as_str(), i.package.name.as_str(), i.reason.as_str())).collect();
        assert_eq!(shown, [("Remove", "pipewire-media-session", "Obsoleted"), ("Upgrade", "nano", "User"), ("Install", "wireplumber", "Dependency")]);
        let _ = std::fs::remove_dir_all(&root);
    }
}
