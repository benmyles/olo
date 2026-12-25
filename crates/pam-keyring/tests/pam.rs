//! The module in a real PAM run (private services, as olo-login's
//! tests): a password asked and checked, a session opened, and the key
//! the password gives is in the session's keyring, readable by the
//! login's processes. (The test joins a new session keyring of its own
//! first, as pam_keyinit gives a login, which needs root.)

#[path = "../../../tools/dev/test_dir.rs"]
mod test_dir;

use olo_greet::{
    PromptKind,
    pam::{Answer, Pam},
};

fn me() -> (String, u32) {
    // SAFETY: getpwuid's static entry, copied at once.
    unsafe {
        let pw = libc::getpwuid(libc::getuid());
        (std::ffi::CStr::from_ptr((*pw).pw_name).to_string_lossy().into_owned(), libc::getuid())
    }
}

/// The key named `name` in this process's session keyring.
fn session_key(name: &str) -> Option<Vec<u8>> {
    use olo_pal_sys::auth::{SessionKeyBridge, SessionKeyBridgeTrait as _};
    SessionKeyBridge::read_login_key(name).ok().flatten()
}

#[test]
fn the_login_password_s_key_reaches_the_session_keyring() {
    let module = std::env::current_exe().unwrap().parent().unwrap().join("libpam_olo_keyring.so");
    if !module.exists() {
        eprintln!("no {}: built with the library", module.display());
        return;
    }
    use olo_pal_sys::auth::{SessionKeyBridge, SessionKeyBridgeTrait as _};
    SessionKeyBridge::join_private_session_keyring().unwrap();
    let folder = test_dir::new("pam-");
    let dir = folder.path();
    let script = dir.join("check.sh");
    std::fs::write(&script, "#!/bin/sh\nread -r p\n[ \"$p\" = \"open sesame\" ]\n").unwrap();
    std::fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    std::fs::write(
        dir.join("login"),
        format!(
            "auth required pam_exec.so type=auth expose_authtok quiet {}\nauth optional {m}\nauth required pam_permit.so\naccount required pam_permit.so\nsession required pam_permit.so\nsession optional {m}\n",
            script.display(),
            m = module.display()
        ),
    )
    .unwrap();
    // (pam_permit stands in for pam_unix: a stack whose modules are all
    // optional or ignored is refused.) A login with no password (a face,
    // a fingerprint): nothing kept.
    std::fs::write(
        dir.join("nopassword"),
        format!("auth required pam_permit.so\nauth optional {m}\naccount required pam_permit.so\nsession required pam_permit.so\nsession optional {m}\n", m = module.display()),
    )
    .unwrap();
    let (user, uid) = me();
    let converse = || -> olo_greet::pam::Converse {
        Box::new(|kind, _text: &str| match kind {
            PromptKind::Secret | PromptKind::Visible => Answer::Said(Some("open sesame".to_owned())),
            _ => Answer::Said(None),
        })
    };
    let mut p = Pam::start("nopassword", &user, Some(dir), converse()).unwrap();
    assert_eq!(p.authenticate(), Ok(()));
    p.open_session().unwrap();
    assert_eq!(session_key(pam_olo_keyring::KEY_NAME), None);
    drop(p);
    let mut p = Pam::start("login", &user, Some(dir), converse()).unwrap();
    assert_eq!(p.authenticate(), Ok(()));
    p.open_session().unwrap();
    let kept = session_key(pam_olo_keyring::KEY_NAME).expect("the key in the session keyring");
    assert_eq!(kept.as_slice(), pam_olo_keyring::login_key(b"open sesame", uid, &pam_olo_keyring::machine_id()).as_slice());
    drop(p);
}
