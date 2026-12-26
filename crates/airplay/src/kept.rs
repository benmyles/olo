//! The pairings kept: for each receiver paired with, who it is and the
//! keys that prove us to each other ([`crate::pairing::Credentials`]), in
//! a file of the person's own that only they can read
//! (`airplay/pairings.json` in Olo's state folder). A receiver is known
//! by its id, which stays the same when it's renamed.
//!
//! A Chromecast has no pairing (any sender on its network may use it):
//! one is kept here when the person adds it, with no keys, so the menus
//! list the ones they use and not every one a neighbour's Wi-Fi shows.
//!
//! (A pairing's key lets its holder send to that receiver, nothing
//! more; it's kept as others keep theirs, and could move into
//! Passwords.)

use std::path::PathBuf;

use olo_protocol::airplay::{CAST_NAME, Speaks};
use serde::{Deserialize, Serialize};

use crate::pairing::Credentials;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Kept {
    /// The receiver's id as it announces it ("AA:BB:CC:DD:EE:FF").
    pub device_id: String,
    /// Its name when it was paired with (it may have been renamed).
    pub name: String,
    /// [`Credentials::to_line`]; nothing for a Chromecast. (Always
    /// there: an Olo from before Chromecasts reads the whole file only if
    /// every receiver in it has one, and would forget them all.)
    pub credentials: String,
    #[serde(default, skip_serializing_if = "Speaks::is_airplay")]
    pub speaks: Speaks,
}

impl Kept {
    pub fn credentials(&self) -> Option<Credentials> {
        Credentials::from_line(&self.credentials)
    }
}

pub fn path() -> PathBuf {
    olo_protocol::airplay::pairings_path()
}

pub fn all() -> Vec<Kept> {
    std::fs::read_to_string(path()).map(|text| read(&text)).unwrap_or_default()
}

fn read(text: &str) -> Vec<Kept> {
    let mut all: Vec<Kept> = serde_json::from_str(text).unwrap_or_default();
    all.iter_mut().for_each(|k| k.speaks = k.speaks.or_by(Some(&k.credentials)));
    all
}

/// Those `which` names, in any case: the one of that id, else all of
/// that name (`cast:NAME`: Chromecasts only).
pub fn named(which: &str) -> Vec<Kept> {
    among(all(), which)
}

fn among(all: Vec<Kept>, which: &str) -> Vec<Kept> {
    if let Some(one) = all.iter().find(|k| !k.device_id.is_empty() && k.device_id.eq_ignore_ascii_case(which)) {
        return vec![one.clone()];
    }
    let (cast, name) = which.strip_prefix(CAST_NAME).map_or((false, which), |name| (true, name));
    all.into_iter().filter(|k| k.name.eq_ignore_ascii_case(name) && (!cast || k.speaks == Speaks::Cast)).collect()
}

/// Those whose name begins as `which`, in any case (`cast:NAME`:
/// Chromecasts only).
pub fn begun(which: &str) -> Vec<Kept> {
    beginning(all(), which)
}

fn beginning(mut all: Vec<Kept>, which: &str) -> Vec<Kept> {
    let (cast, name) = which.strip_prefix(CAST_NAME).map_or((false, which), |name| (true, name));
    let name = name.to_lowercase();
    all.retain(|k| k.name.to_lowercase().starts_with(&name) && (!cast || k.speaks == Speaks::Cast));
    all
}

/// The receiver of this id that's kept, or (it announced none) of this
/// name, among those that speak `speaks`. (An AirPlay receiver of the
/// name and another id is tried: it has to prove who it is. A Chromecast
/// proves nothing: one of another id, or that says none where one is
/// kept, is another.)
pub fn of(speaks: Speaks, device_id: &str, name: &str) -> Option<Kept> {
    known(all(), speaks, device_id, name)
}

fn known(mut all: Vec<Kept>, speaks: Speaks, device_id: &str, name: &str) -> Option<Kept> {
    all.retain(|k| k.speaks == speaks);
    let by_name = |k: &&Kept| k.name == name && (speaks.is_airplay() || k.device_id.is_empty());
    all.iter().find(|k| !device_id.is_empty() && k.device_id.eq_ignore_ascii_case(device_id)).or_else(|| all.iter().find(by_name)).cloned()
}

/// Keep a pairing, in place of any with the same receiver: the one of
/// its id, or (either without an id) of its name. Two receivers that
/// share a name and differ in id are two.
pub fn keep(new: Kept) -> std::io::Result<()> {
    let _alone = alone()?;
    let mut all = all();
    all.retain(|k| !same(k, &new));
    all.push(new);
    write(&all)
}

fn same(a: &Kept, b: &Kept) -> bool {
    if a.speaks != b.speaks {
        return false;
    }
    if a.device_id.is_empty() || b.device_id.is_empty() { a.name == b.name } else { a.device_id.eq_ignore_ascii_case(&b.device_id) }
}

/// Forget this one, and no other (a television kept both ways has two of
/// one name); false if it isn't kept.
pub fn forget(one: &Kept) -> std::io::Result<bool> {
    let _alone = alone()?;
    let mut all = all();
    let Some(at) = all.iter().position(|k| k == one) else { return Ok(false) };
    all.remove(at);
    write(&all)?;
    Ok(true)
}

/// The file's to change, by no one else till this is dropped: what two
/// programs add at once is all kept. (A file of its own is locked: the
/// list's is another each time it's written.)
fn alone() -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
    let path = path();
    let dir = path.parent().expect("a folder");
    std::fs::create_dir_all(dir)?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    let lock = std::fs::OpenOptions::new().write(true).create(true).truncate(false).mode(0o600).open(path.with_extension("lock"))?;
    lock.lock()?;
    Ok(lock)
}

/// (With the file [`alone`]'s.)
fn write(all: &[Kept]) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt as _;
    let path = path();
    // (Whole or not at all, and never readable by another on its way.)
    let tmp = path.with_extension("json.new");
    {
        use std::io::Write as _;
        let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
        f.write_all(serde_json::to_string_pretty(all).unwrap_or_else(|_| "[]".into()).as_bytes())?;
    }
    std::fs::rename(tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kept(id: &str, name: &str) -> Kept {
        Kept { device_id: id.into(), name: name.into(), credentials: "aa:bb".into(), speaks: Speaks::AirPlay }
    }

    #[test]
    fn one_receiver_is_one_by_its_id_whatever_its_called() {
        assert!(same(&kept("AA:BB", "Front Room"), &kept("aa:bb", "Den")));
        assert!(!same(&kept("AA:BB", "Front Room"), &kept("CC:DD", "Front Room")));
        assert!(same(&kept("", "Front Room"), &kept("CC:DD", "Front Room")));
        assert!(!same(&kept("", "Front Room"), &kept("", "Den")));
        // A television kept both ways is two, whatever its name.
        assert!(!same(&kept("", "Front Room"), &cast("0123abcd", "Front Room")));
    }

    fn cast(id: &str, name: &str) -> Kept {
        Kept { credentials: String::new(), speaks: Speaks::Cast, ..kept(id, name) }
    }

    /// An AirPlay pairing is written as it was before Chromecasts, and a
    /// Chromecast with every field that Olo asks for; written again by
    /// that Olo, it's a Chromecast still.
    #[test]
    fn an_olo_from_before_chromecasts_reads_and_writes_the_file() {
        #[derive(Serialize, Deserialize)]
        struct Before {
            device_id: String,
            name: String,
            credentials: String,
        }
        let all = [kept("AA:BB", "Front Room"), cast("0123abcd", "Den")];
        let text = serde_json::to_string(&all).unwrap();
        assert_eq!(read(&text), all);
        assert_eq!(text.matches("speaks").count(), 1);
        let before: Vec<Before> = serde_json::from_str(&text).unwrap();
        let text = serde_json::to_string(&before).unwrap();
        assert!(!text.contains("speaks"));
        assert_eq!(read(&text), all);
    }

    /// A receiver there is the one kept by its id; by its name alone
    /// where that proves enough.
    #[test]
    fn which_one_answered() {
        let all = vec![kept("AA:BB", "Den"), cast("0123abcd", "Den"), cast("", "Attic")];
        let of = |speaks, id: &str, name: &str| known(all.clone(), speaks, id, name);
        assert_eq!(of(Speaks::AirPlay, "cc:dd", "Den"), Some(all[0].clone()));
        assert_eq!(of(Speaks::Cast, "0123ABCD", "Renamed"), Some(all[1].clone()));
        assert_eq!((of(Speaks::Cast, "99", "Den"), of(Speaks::Cast, "", "Den"), of(Speaks::Cast, "aa:bb", "Den")), (None, None, None));
        assert_eq!((of(Speaks::Cast, "99", "Attic"), of(Speaks::Cast, "", "Attic")), (Some(all[2].clone()), Some(all[2].clone())));
        let begun = |which: &str| beginning(all.clone(), which);
        assert_eq!((begun("D"), begun("cast:d"), begun("attics")), (all[..2].to_vec(), all[1..2].to_vec(), vec![]));
    }

    /// A television kept both ways, told apart by its ids or as a
    /// Chromecast; its name alone is both.
    #[test]
    fn which_is_named() {
        let all = vec![kept("AA:BB", "Den"), cast("0123abcd", "Den"), cast("", "Attic")];
        let of = |which: &str| among(all.clone(), which);
        assert_eq!((of("aa:bb"), of("0123ABCD"), of("cast:den")), (vec![all[0].clone()], vec![all[1].clone()], vec![all[1].clone()]));
        assert_eq!((of("den"), of("cast:Attic"), of("Kitchen"), of("")), (all[..2].to_vec(), all[2..].to_vec(), vec![], vec![]));
    }
}
