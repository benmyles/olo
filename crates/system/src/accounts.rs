//! The user accounts' service (AccountsService, on the system bus): what
//! it changes asks polkit, which lets root. And this user's login shell
//! as the password database has it, read (as every entry of it this crate
//! reads) into a buffer of the call's own, whatever thread asks.

use std::path::PathBuf;

use crate::{Result, bus};

/// Where Olo Doctor puts Olo's build of brush (and makes it the login
/// shell), a suggestion taken.
pub const BRUSH: &str = "/usr/local/bin/brush";

const DEST: &str = "org.freedesktop.Accounts";

/// This user's name and login shell (the password database's, as it is
/// now: one changed since login included). May ask NSS (SSSD, LDAP):
/// off the UI thread.
pub fn login_shell() -> Option<(String, PathBuf)> {
    // SAFETY: getuid has no preconditions.
    let record = passwd(Key::Uid(unsafe { libc::getuid() }))?;
    Some((record.name?, PathBuf::from(record.shell?)))
}

/// Which account [`passwd`] reads.
pub(crate) enum Key<'a> {
    Uid(libc::uid_t),
    Name(&'a std::ffi::CStr),
}

/// What the password database says of one account; a field none where
/// its entry has none.
pub(crate) struct Passwd {
    pub name: Option<String>,
    pub gecos: Option<String>,
    pub shell: Option<String>,
}

/// The most [`passwd`]'s buffer grows to: an entry that needs more is
/// taken for none.
const PASSWD_MOST: usize = 1 << 20;

/// Account `key`'s entry in the password database, read with the `_r`
/// call (`getpwuid_r`, `getpwnam_r`) into a buffer of this call's own:
/// first the size the C library suggests, else 1 KiB, doubled while it
/// says too small, to 1 MiB. None where there is no entry, or it can't
/// be read. Never `getpwuid` or `getpwnam`: their record and line
/// buffer are the whole process's, which two threads asking at once
/// tear (glibc: another account's fields read back) or free under each
/// other (musl: SIGSEGV; docs/AGENT-NOTES.md, pw-threads).
pub(crate) fn passwd(key: Key<'_>) -> Option<Passwd> {
    use std::ffi::CStr;
    // SAFETY: sysconf has no preconditions.
    let suggested = unsafe { libc::sysconf(libc::_SC_GETPW_R_SIZE_MAX) };
    let mut size = usize::try_from(suggested).ok().filter(|n| (1..=PASSWD_MOST).contains(n)).unwrap_or(1024);
    loop {
        let mut buf = vec![0u8; size];
        // SAFETY: a zeroed `passwd` is a valid empty one, filled below.
        let mut pw: libc::passwd = unsafe { std::mem::zeroed() };
        let mut found: *mut libc::passwd = std::ptr::null_mut();
        // SAFETY: each call writes only into `pw`, `buf` and `found`, all
        // this call's own; the entry's strings point into `buf`, read
        // below while it lives. `Name`'s is a nul-ended string of the
        // caller's.
        let said = unsafe {
            match key {
                Key::Uid(uid) => libc::getpwuid_r(uid, &mut pw, buf.as_mut_ptr().cast(), buf.len(), &mut found),
                Key::Name(name) => libc::getpwnam_r(name.as_ptr(), &mut pw, buf.as_mut_ptr().cast(), buf.len(), &mut found),
            }
        };
        match said {
            0 if found.is_null() => return None,
            0 => {
                // SAFETY: each a string the call ended with a nul, in `buf`, or null.
                let text = |p: *const libc::c_char| (!p.is_null()).then(|| unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned());
                return Some(Passwd { name: text(pw.pw_name), gecos: text(pw.pw_gecos), shell: text(pw.pw_shell) });
            }
            libc::EINTR => {}
            libc::ERANGE if size < PASSWD_MOST => size = (size * 2).min(PASSWD_MOST),
            _ => return None,
        }
    }
}

/// Make `shell` `user`'s login shell.
pub fn set_shell(user: &str, shell: &str) -> Result<()> {
    let conn = bus::system()?;
    let path: zvariant::OwnedObjectPath = bus::call(conn, DEST, "/org/freedesktop/Accounts", "org.freedesktop.Accounts", "FindUserByName", &(user,))?;
    bus::call::<_, ()>(conn, DEST, path.as_str(), "org.freedesktop.Accounts.User", "SetShell", &(shell,))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    /// Many threads asking at once each read the whole entry, the same as
    /// one asking alone: the user's name, full name and login shell.
    /// `getpwuid`'s and `getpwnam`'s one record, which these read before,
    /// was torn there (glibc: another account's fields read back about once
    /// in 50,000 reads from 16 threads), and Terminal's sudo, Rex's unlock
    /// and Preferences' keys threads asked at once.
    #[test]
    fn many_threads_asking_at_once_each_read_the_whole_entry() {
        let user = crate::auth::current_user().expect("the user's name");
        let alone = (Some(user.clone()), crate::auth::full_name(&user), super::login_shell());
        assert!(alone.2.is_some(), "the user's entry has no login shell");
        let (asked, wrong) = (AtomicU64::new(0), AtomicU64::new(0));
        std::thread::scope(|s| {
            for _ in 0..16 {
                s.spawn(|| {
                    for _ in 0..5_000 {
                        let read = (crate::auth::current_user(), crate::auth::full_name(&user), super::login_shell());
                        if read != alone {
                            wrong.fetch_add(1, Ordering::Relaxed);
                        }
                        asked.fetch_add(1, Ordering::Relaxed);
                    }
                });
            }
        });
        // (Counts only: no name or path of the account in what it prints.)
        assert_eq!(wrong.load(Ordering::Relaxed), 0, "of {} reads from 16 threads at once, some weren't the entry one thread read alone", asked.load(Ordering::Relaxed));
    }
}
