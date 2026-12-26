//! The one capability Olo's login hands on, and how it goes from hand to
//! hand. Intel's graphics drivers give a program's work the GPU's high
//! priority only where the program has `CAP_SYS_NICE` (Mesa asks the
//! kernel for the ordinary one otherwise, and says nothing): so the
//! person's own compositor, and nothing else, is to have it.
//!
//! The login checks the administrator's per-account marker and sets exactly
//! one bit on the change to the selected UID. The session and compositor
//! drop the inheritable and ambient sets before starting work. A fork still
//! copies the calling thread's credentials until they are dropped or the
//! child executes an ordinary file. The session prepares its current thread
//! for an exec only for its seat compositor or its own replacement.
//! A private copy of either launcher can inspect its parent. It drops
//! the bit before replying to Passwords or the locker (see passwords).

/// `CAP_SYS_NICE`.
pub const SYS_NICE: u32 = 23;

mod choice;
pub mod passwords;
pub use choice::{CHOICE_DIR, OLD_SWITCH, chosen, set_choice};

/// Whether process `pid` may use `cap` now, as anyone can read it (its
/// status: a process that holds a capability can't otherwise be looked
/// into by one that doesn't).
pub fn held_by(pid: u32, cap: u32) -> bool {
    use olo_pal_core::capabilities::{CapabilityProvider, CapabilityProviderTrait as _};
    use olo_pal_core::process::{Pid, ProcessInspector, ProcessInspectorTrait as _};
    if !CapabilityProvider::capabilities().process_capabilities || cap >= 64 {
        return false;
    }
    ProcessInspector::capabilities(Pid(pid)).is_ok_and(|c| c.effective & (1u64 << cap) != 0)
}

/// [`held_by`], from a process's status as read.
pub fn effective_in(status: &str, cap: u32) -> bool {
    status.lines().find_map(|l| l.strip_prefix("CapEff:")).and_then(|hex| u64::from_str_radix(hex.trim(), 16).ok()).is_some_and(|held| held & (1 << cap) != 0)
}

fn pal_to_io(err: olo_pal_sys::PalError) -> std::io::Error {
    match err {
        olo_pal_sys::PalError::Io(e) => e,
        olo_pal_sys::PalError::PermissionDenied => std::io::Error::from(std::io::ErrorKind::PermissionDenied),
        olo_pal_sys::PalError::NotFound => std::io::Error::from(std::io::ErrorKind::NotFound),
        olo_pal_sys::PalError::Unsupported(_) => std::io::Error::from(std::io::ErrorKind::Unsupported),
        other => std::io::Error::other(other.to_string()),
    }
}

/// Whether this process may use `cap` now.
pub fn held(cap: u32) -> bool {
    use olo_pal_sys::tuning::{ProcessPrivilegeControl, ProcessPrivilegeControlTrait as _};
    ProcessPrivilegeControl::cap_held(cap)
}

/// What this process holds stays through a change of user (cleared by
/// the kernel at the next program's start).
pub fn keep() {
    let _ = keep_for_login();
}

pub fn keep_for_login() -> std::io::Result<()> {
    use olo_pal_sys::tuning::{ProcessPrivilegeControl, ProcessPrivilegeControlTrait as _};
    ProcessPrivilegeControl::keep_caps().map_err(pal_to_io)
}

fn set_exact(cap: Option<u32>, forward: bool) -> std::io::Result<()> {
    use olo_pal_sys::tuning::{ProcessPrivilegeControl, ProcessPrivilegeControlTrait as _};
    ProcessPrivilegeControl::set_exact_cap(cap, forward).map_err(pal_to_io)
}

/// Keep the exact effective and permitted bit requested, with nothing inheritable or ambient.
pub fn rest(cap: Option<u32>) -> std::io::Result<()> {
    set_exact(cap, false)
}

pub fn narrow(cap: u32) -> bool {
    if set_exact(Some(cap), true).is_ok() {
        return true;
    }
    let _ = rest(None);
    false
}

/// Prepare the current thread for the one intended exec. The caller must
/// restore its resting state on every error, including a returned exec.
pub fn for_exec(cap: u32) -> std::io::Result<()> {
    use olo_pal_sys::tuning::{ProcessPrivilegeControl, ProcessPrivilegeControlTrait as _};
    set_exact(Some(cap), true)?;
    ProcessPrivilegeControl::raise_ambient_cap(cap).map_err(pal_to_io)
}

/// The ambient bit this thread actually received for an ordinary exec.
pub fn ambient(cap: u32) -> bool {
    use olo_pal_sys::tuning::{ProcessPrivilegeControl, ProcessPrivilegeControlTrait as _};
    ProcessPrivilegeControl::ambient_cap_is_set(cap)
}

/// The next program this process starts (itself, by `exec`) has `cap`.
pub fn hand_on(cap: u32) -> bool {
    use olo_pal_sys::tuning::{ProcessPrivilegeControl, ProcessPrivilegeControlTrait as _};
    ProcessPrivilegeControl::raise_ambient_cap(cap).is_ok()
}

/// Clear ambient capabilities by dropping inheritable capabilities while
/// preserving `SYS_NICE` in effective and permitted if held.
pub fn hand_on_nothing() {
    let _ = rest(held(SYS_NICE).then_some(SYS_NICE));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An ordinary account's process holds nothing and can hand nothing
    /// on; asking changes nothing (tests don't run as root).
    #[test]
    fn nothing_to_hand_on_without_it() {
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        assert!(!held(SYS_NICE));
        assert!(!hand_on(SYS_NICE));
        hand_on_nothing();
        assert!(!held(SYS_NICE));
        assert!(rest(None).is_ok());
        assert!(!held_by(std::process::id(), SYS_NICE));
        assert!(effective_in("Name:\tx\nCapEff:\t0000000000800000\n", SYS_NICE) && !effective_in("CapEff:\t0000000000000000\n", SYS_NICE) && !effective_in("", SYS_NICE));
    }

    /// The owner's choice is a plain file of theirs that nobody else may
    /// write, in a directory the same: anything else is no choice.
    #[test]
    fn the_choice_is_the_owners_file_and_nothing_else() {
        use std::os::unix::fs::PermissionsExt as _;
        let scratch = crate::test_dir::new("caps-choice-");
        let root = scratch.path();
        // SAFETY: getuid has no preconditions.
        let me = unsafe { libc::getuid() };
        assert!(!chosen(root, me, 1000));
        let file = root.join(CHOICE_DIR).join("1000");
        let dir = file.parent().unwrap();
        std::fs::create_dir_all(dir).unwrap();
        let mode = |p: &std::path::Path, m: u32| std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).unwrap();
        // (Every folder on the way as root's are, whatever the umask: under
        // 0002, the scratch folder, etc and etc/olo were writable by their
        // group, and refused.)
        for d in [root.to_path_buf(), root.join("etc"), root.join("etc/olo"), dir.to_path_buf()] {
            mode(&d, 0o755);
        }
        set_choice(root, me, 1000, true).unwrap();
        assert!(!chosen(root, me, 1001));
        mode(&file, 0o644);
        assert!(chosen(root, me, 1000));
        // Someone else's; writable by others; in a directory others may
        // write; a link to a file.
        assert!(!chosen(root, me + 1, 1000));
        mode(&file, 0o664);
        assert!(!chosen(root, me, 1000));
        mode(&file, 0o644);
        mode(dir, 0o777);
        assert!(!chosen(root, me, 1000));
        mode(dir, 0o755);
        std::fs::rename(&file, dir.join("real")).unwrap();
        std::os::unix::fs::symlink(dir.join("real"), &file).unwrap();
        assert!(!chosen(root, me, 1000));
        assert!(set_choice(root, me, 1000, true).is_err());
    }
}
