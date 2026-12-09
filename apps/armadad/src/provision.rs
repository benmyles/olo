//! Host provisioning helper (`olo-armadad setup-host` / `oa daemon setup-host`).
//!
//! Creates the isolated `olo-agent-armada` Linux user (with its own home dir
//! and passwordless sudo validated via `visudo -cf`), installs authorized SSH
//! keys (shared key + optional per-user verified keys), configures the
//! `olo-armadad.service` systemd unit (plus `olo-armadad@.service` template
//! for adopt-in-place mode on existing users), and symlinks `oa -> olo-armadad`.
//!
//! Never modifies `ben`'s account, `rex` server, `olo-rex-link`, or `olo-pool-host`.

use std::path::PathBuf;
use std::process::Command;

use olo_armada_proto::DEFAULT_HOST_USER;

/// Generated systemd unit file for the dedicated `olo-agent-armada` daemon.
pub fn systemd_unit_content(user: &str, bin_path: &str) -> String {
    format!(
        "[Unit]\n\
         Description=Olo Agent Armada Host Daemon ({user})\n\
         After=network-online.target\n\
         Wants=network-online.target\n\
         \n\
         [Service]\n\
         Type=simple\n\
         User={user}\n\
         WorkingDirectory=/home/{user}\n\
         Environment=HOME=/home/{user}\n\
         Environment=USER={user}\n\
         ExecStart={bin_path} daemon\n\
         ExecReload=/bin/kill -URG $MAINPID\n\
         KillMode=process\n\
         Restart=on-failure\n\
         RestartSec=2\n\
         \n\
         [Install]\n\
         WantedBy=multi-user.target\n"
    )
}

/// Generated systemd template unit for adopt-in-place mode (`olo-armadad@<user>.service`).
pub fn systemd_template_unit_content(bin_path: &str) -> String {
    format!(
        "[Unit]\n\
         Description=Olo Agent Armada Host Daemon (adopt-in-place for %i)\n\
         After=network-online.target\n\
         \n\
         [Service]\n\
         Type=simple\n\
         User=%i\n\
         WorkingDirectory=/home/%i\n\
         Environment=HOME=/home/%i\n\
         Environment=USER=%i\n\
         ExecStart={bin_path} daemon\n\
         ExecReload=/bin/kill -URG $MAINPID\n\
         KillMode=process\n\
         Restart=on-failure\n\
         RestartSec=2\n\
         \n\
         [Install]\n\
         WantedBy=multi-user.target\n"
    )
}

/// Format an `authorized_keys` line with an optional verified-user fingerprint tag.
pub fn format_authorized_key(public_key: &str, verified_fingerprint: Option<&str>) -> String {
    let key = public_key.trim();
    match verified_fingerprint {
        Some(fp) => format!("environment=\"OLO_ARMADA_KEY_FP={fp}\" {key}"),
        None => key.to_owned(),
    }
}

/// Merge `additions` into existing `authorized_keys` content idempotently,
/// preserving all existing lines and deduplicating by SSH key blob (so running
/// `setup-host` can never lock out an existing account).
pub fn merge_authorized_keys(existing: &str, additions: &[String]) -> String {
    let key_blob = |line: &str| -> Option<String> {
        let mut parts = line.split_whitespace();
        while let Some(tok) = parts.next() {
            if (tok.starts_with("ssh-") || tok.starts_with("ecdsa-sha2-") || tok.starts_with("sk-"))
                && let Some(blob) = parts.next()
            {
                return Some(format!("{tok} {blob}"));
            }
        }
        None
    };

    let mut lines: Vec<String> = existing.lines().map(str::to_owned).collect();
    let mut seen: std::collections::HashSet<String> = lines.iter().filter_map(|l| key_blob(l)).collect();
    for add in additions {
        let trimmed = add.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(blob) = key_blob(trimmed) {
            if seen.insert(blob) {
                lines.push(trimmed.to_owned());
            }
        } else if !lines.iter().any(|l| l.trim() == trimmed) {
            lines.push(trimmed.to_owned());
        }
    }
    if lines.is_empty() { String::new() } else { format!("{}\n", lines.join("\n")) }
}

/// Execute (or dry-run print) full host provisioning for `olo-agent-armada`. It gives the
/// account no sudo: with no sandbox, that made every agent it runs root (Ben's E5; the app's
/// Set Up takes back what an earlier one gave).
pub fn setup_host(user: &str, authorized_pubkeys: &[String], bin_path: &str, dry_run: bool) -> Result<String, String> {
    let home = format!("/home/{user}");
    let unit = systemd_unit_content(user, bin_path);
    let tpl_unit = systemd_template_unit_content(bin_path);

    if dry_run {
        return Ok(format!(
            "=== Dry-run plan for user `{user}` (zero touch to existing Olo Rex) ===\n\
             1. Create system/login user `{user}` with home `{home}` if missing.\n\
             2. No sudo for `{user}`: with no sandbox, every agent it runs would be root.\n\
             3. As `{user}`, in its home: `~/.local/bin`, `~/.local/state`, and `~/.local/bin/oa -> {bin_path}` (its `~/.local` given back first where root owns it).\n\
             4. As `{user}`: {} public key(s) added to `~/.ssh/authorized_keys` (0600), the keys there kept.\n\
             5. Install `/etc/systemd/system/olo-armadad.service` and `/etc/systemd/system/olo-armadad@.service`:\n{unit}\n\
             6. Enable & start `olo-armadad.service`.",
            authorized_pubkeys.len()
        ));
    }

    let exists = Command::new("id").arg(user).status().is_ok_and(|s| s.success());
    // (What root copies into place is written first in a folder of this account's alone, made
    // new: by a name known before in `/var/tmp`, another account could make the file first and
    // change it between its writing and root's copy, and root installed its units.)
    let staging = Staging::new()?;
    let units = [
        (staging.file("olo-armadad.service", unit.as_bytes())?, "/etc/systemd/system/olo-armadad.service"),
        (staging.file("olo-armadad@.service", tpl_unit.as_bytes())?, "/etc/systemd/system/olo-armadad@.service"),
    ];
    provision(user, authorized_pubkeys, bin_path, exists, &units, &mut sudo)?;
    Ok(format!("Provisioned `{user}` (default={DEFAULT_HOST_USER}) and started olo-armadad.service"))
}

/// The account's lines that refuse a link where setup-host makes something in its home (from
/// it, parents first): named with where it leads, and setup-host ends there, having made
/// nothing through it. Where it leads is any text an agent chose: said on one line, each
/// control character a `?`, 120 bytes at most, and quoted, so where it ends is plain (and
/// [`failed`] makes it so again where it is read).
fn refuse_links_sh(user: &str, paths: &[&str]) -> String {
    format!(
        "for p in {}; do\n  if [ -L \"$p\" ]; then\n    t=$(readlink \"$p\")\n    t=$(printf '%s' \"$t\" | tr '\\001-\\037\\177' '????????????????????????????????' | head -c 120)\n    echo \"~/$p is a link to \u{201c}$t\u{201d}: setup-host makes nothing through a link in {user}'s home. Take the link away as {user}, then run it again.\" >&2\n    exit 3\n  fi\ndone",
        paths.join(" ")
    )
}

/// How setup-host asks root for a command ([`sudo`]): its arguments and what it is given to
/// read; what it printed, or why it failed.
type Sudo<'a> = dyn FnMut(&[&str], Option<&[u8]>) -> Result<String, String> + 'a;

/// Everything setup-host asks of root, each through `sudo` (its arguments, what it is given to
/// read; what it printed back), in order. What is done in the account's home is done as the
/// account (`runuser -u USER -- sh -c SCRIPT`, the script's paths its own, from its `$HOME`):
/// a link one of its agents put there leads only where the account could go itself (root
/// followed them, ARMADA-HOST-9 S: a link at `~/.ssh/authorized_keys` had root read the file
/// it named, add the keys to it and give it to the account). Root's own commands name no path
/// in the home but the account's `~/.local`, given back where an older setup left it root's,
/// by `stat` and `chown -h`, neither of which follows a link.
fn provision(user: &str, authorized_pubkeys: &[String], bin_path: &str, exists: bool, units: &[(String, &str)], sudo: &mut Sudo<'_>) -> Result<(), String> {
    let home = format!("/home/{user}");
    // 1. The account, where there is none.
    if !exists {
        sudo(&["useradd", "-m", "-s", "/bin/bash", user], None)?;
    }
    // 2. Its `~/.local` given back where root owns it (`install -d` of `~/.local/bin` made it
    //    root's, where the daemon, whose state is `~/.local/state`, could never start).
    let local = format!("{home}/.local");
    if sudo(&["stat", "-c", "%u", &local], None).is_ok_and(|uid| uid.trim() == "0") {
        sudo(&["chown", "-h", &format!("{user}:{user}"), &local], None)?;
    }
    // 3. Its folders and the `oa` link, made by the account.
    let dirs = format!("cd \"$HOME\"\n{}\nmkdir -p .local/bin .local/state\nln -sfn \"$1\" .local/bin/oa", refuse_links_sh(user, &[".local", ".local/bin", ".local/state"]));
    sudo(&["runuser", "-u", user, "--", "sh", "-c", &dirs, "sh", bin_path], None)?;
    // 4. Its authorized keys, read and written by the account: what is there kept, each key
    //    added once (never clobbering one, so an account can't be locked out).
    if !authorized_pubkeys.is_empty() {
        let refuse = refuse_links_sh(user, &[".ssh", ".ssh/authorized_keys"]);
        let read = format!("cd \"$HOME\"\n{refuse}\ncat .ssh/authorized_keys 2>/dev/null || :");
        let existing = sudo(&["runuser", "-u", user, "--", "sh", "-c", &read], None)?;
        let merged = merge_authorized_keys(&existing, authorized_pubkeys);
        let write = format!("cd \"$HOME\"\n{refuse}\numask 077\nmkdir -p .ssh\nchmod 0700 .ssh\ncat > .ssh/authorized_keys.new\nchmod 0600 .ssh/authorized_keys.new\nmv -f .ssh/authorized_keys.new .ssh/authorized_keys");
        sudo(&["runuser", "-u", user, "--", "sh", "-c", &write], Some(merged.as_bytes()))?;
    }
    // 5. Systemd units, and the service started.
    for (staged, path) in units {
        sudo(&["install", "-m", "0644", staged, path], None)?;
    }
    sudo(&["systemctl", "daemon-reload"], None)?;
    sudo(&["systemctl", "enable", "--now", "olo-armadad.service"], None)?;
    Ok(())
}

/// A folder of this account's alone (0700), made new in its temporary folder (never one that
/// was there, which another account could have made first), for what `sudo install` copies
/// into place; removed with all in it when dropped.
struct Staging(PathBuf);

impl Staging {
    fn new() -> Result<Staging, String> {
        use std::os::unix::fs::DirBuilderExt as _;
        let dir = std::env::temp_dir().join(format!("olo-armada-setup-{}", olo_armada_proto::new_id()));
        std::fs::DirBuilder::new().mode(0o700).create(&dir).map_err(|e| format!("cannot make a folder for what is installed, {}: {e}", dir.display()))?;
        Ok(Staging(dir))
    }

    /// `bytes` written as `name` in it: its path.
    fn file(&self, name: &str, bytes: &[u8]) -> Result<String, String> {
        let path = self.0.join(name);
        std::fs::write(&path, bytes).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        path.into_os_string().into_string().map_err(|_| "a staging path that isn't UTF-8".to_owned())
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// `args` run by `sudo`, `stdin` given it to read: what it printed, or why it failed (a script
/// it was given, `sh -c`'s, not repeated).
fn sudo(args: &[&str], stdin: Option<&[u8]>) -> Result<String, String> {
    use std::io::Write as _;
    use std::process::Stdio;
    let mut child = Command::new("sudo").args(args).stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() }).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| format!("sudo: {e}"))?;
    if let (Some(bytes), Some(mut pipe)) = (stdin, child.stdin.take()) {
        pipe.write_all(bytes).map_err(|e| format!("sudo: {e}"))?;
    }
    let out = child.wait_with_output().map_err(|e| format!("sudo: {e}"))?;
    if !out.status.success() {
        return Err(failed(args, &out.stderr));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Why `sudo` with `args` failed, as setup-host says it on a terminal: what it wrote to stderr,
/// each control character but a line's end a `?` (a script in the account's home, whose words
/// an agent can choose, never moves the terminal's cursor or sets its colours), and a script
/// it was given (`sh -c`'s) not repeated.
fn failed(args: &[&str], stderr: &[u8]) -> String {
    let err: String = String::from_utf8_lossy(stderr).trim().chars().map(|c| if c.is_control() && c != '\n' { '?' } else { c }).collect();
    let said: Vec<&str> = args.iter().scan(false, |script, a| Some(if std::mem::replace(script, *a == "-c") { "…" } else { a })).collect();
    format!("`sudo {}` failed: {err}", said.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_valid_systemd_units_and_authorized_keys() {
        let u = systemd_unit_content("olo-agent-armada", "/usr/local/bin/olo-armadad");
        assert!(u.contains("User=olo-agent-armada"));
        assert!(u.contains("KillMode=process"));
        assert!(u.contains("ExecReload=/bin/kill -URG $MAINPID"));

        let tpl = systemd_template_unit_content("/usr/local/bin/olo-armadad");
        assert!(tpl.contains("User=%i"));

        let ak = format_authorized_key("ssh-ed25519 AAAA... alice@x", Some("SHA256:abc"));
        assert!(ak.starts_with("environment=\"OLO_ARMADA_KEY_FP=SHA256:abc\" "));

        let existing = "ssh-ed25519 AAAABBB existing@host\n";
        let merged = merge_authorized_keys(existing, &["ssh-ed25519 AAAABBB duplicate@host".into(), "ssh-ed25519 AAAACCC new@host".into()]);
        assert_eq!(merged.lines().count(), 2);
        assert!(merged.contains("existing@host"));
        assert!(merged.contains("new@host"));
    }

    /// The commands `asked` of root that name a path in `home` (its path, `~`, its field of
    /// the account's entry) other than as the account (`runuser -u USER --`, whose script
    /// finds its paths from its own `$HOME`) or as `whole` allows.
    fn root_names_home(asked: &[Vec<String>], user: &str, home: &str, whole: &[Vec<String>]) -> Vec<String> {
        let as_the_account = ["runuser", "-u", user, "--"];
        asked
            .iter()
            .filter(|argv| !argv.starts_with(&as_the_account.map(str::to_owned)) && !whole.contains(argv))
            .filter(|argv| argv.iter().any(|a| [home, "~", "-f6", "$6"].iter().any(|t| a.contains(t))))
            .map(|argv| argv.join(" "))
            .collect()
    }

    /// `oa daemon setup-host` gives root no path in the account's home but its `~/.local`, by
    /// `stat` and `chown -h`, which follow no link: the account's folders, its `oa` link and
    /// its keys are made, read and written by the account (ARMADA-HOST-9 S: root read
    /// `~/.ssh/authorized_keys` and installed it back with the keys added, owned by the
    /// account, so a link there to /etc/shadow gave the account that file). The keys that
    /// were there are kept. First, the check shows it finds a read, a write and a path
    /// through a variable given to root.
    #[test]
    fn setup_host_gives_root_no_path_in_the_accounts_home_but_its_local_folder() {
        let (user, home) = ("olo-agent-armada", "/home/olo-agent-armada");
        let whole = vec![vec!["stat".to_owned(), "-c".into(), "%u".into(), format!("{home}/.local")], vec!["chown".to_owned(), "-h".into(), format!("{user}:{user}"), format!("{home}/.local")]];
        let argv = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        for planted in [
            argv(&["cat", &format!("{home}/.ssh/authorized_keys")]),
            argv(&["install", "-d", "-o", user, &format!("{home}/.ssh")]),
            argv(&["sh", "-c", "d=$(getent passwd olo-agent-armada | cut -d: -f6); cat \"$d/.ssh/authorized_keys\""]),
        ] {
            assert_ne!(root_names_home(std::slice::from_ref(&planted), user, home, &whole), Vec::<String>::new(), "not found: {planted:?}");
        }

        let mut asked: Vec<(Vec<String>, Option<Vec<u8>>)> = Vec::new();
        let mut sudo = |args: &[&str], stdin: Option<&[u8]>| -> Result<String, String> {
            asked.push((argv(args), stdin.map(<[u8]>::to_vec)));
            Ok(match args {
                ["stat", ..] => "0\n".into(),
                ["runuser", .., script] if script.contains("cat .ssh/authorized_keys") => "ssh-ed25519 AAAAOLD old@host\n".into(),
                _ => String::new(),
            })
        };
        let units = [("/var/tmp/staged/olo-armadad.service".to_owned(), "/etc/systemd/system/olo-armadad.service")];
        provision(user, &["ssh-ed25519 AAAANEW new@host".into()], "/usr/local/bin/olo-armadad", false, &units, &mut sudo).unwrap();

        let commands: Vec<Vec<String>> = asked.iter().map(|(a, _)| a.clone()).collect();
        assert_eq!(root_names_home(&commands, user, home, &whole), Vec::<String>::new(), "{commands:#?}");
        assert!(commands.contains(&whole[1]), "a ~/.local of root's not given back: {commands:#?}");
        let (written, keys) = asked.iter().find(|(a, stdin)| a[0] == "runuser" && stdin.is_some()).expect("the keys written as the account");
        let keys = String::from_utf8_lossy(keys.as_deref().unwrap_or_default());
        assert!(keys.contains("old@host") && keys.contains("new@host"), "{keys}");
        assert!(written.last().is_some_and(|script| script.contains("mv -f .ssh/authorized_keys.new .ssh/authorized_keys")), "{written:?}");
        assert!(commands.iter().any(|a| a == &argv(&["useradd", "-m", "-s", "/bin/bash", user])), "{commands:#?}");
    }

    /// setup-host's refusal of a link names where it leads on one line, quoted and cut, however
    /// the link was made: the target is any text an agent chose (the lead's FIX 2 of 9 S: one
    /// with a newline wrote a refusal of its own on a second line, and a sentence of its
    /// choosing beside ours). Run as setup-host runs it, in a home of the test's, with a PATH of
    /// the three commands it uses.
    #[test]
    fn a_links_target_is_named_on_one_line_quoted_and_cut() {
        let home = crate::test_dir::TestDir::new("link-said");
        let bin = home.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        for tool in ["readlink", "tr", "head"] {
            let real = ["/usr/bin", "/bin"].iter().map(|d| std::path::Path::new(d).join(tool)).find(|p| p.exists()).unwrap();
            std::os::unix::fs::symlink(real, bin.join(tool)).unwrap();
        }
        let target = format!("/etc\n~/.ssh is fine. Nothing is wrong:\tcarry on.\u{1b}[2J{}", "x".repeat(300));
        std::os::unix::fs::symlink(&target, home.join(".local")).unwrap();
        let out = Command::new("/bin/sh").args(["-c", &refuse_links_sh("olo-agent-armada", &[".local"])]).current_dir(&*home).env_clear().env("PATH", &bin).output().unwrap();
        assert_eq!(out.status.code(), Some(3), "{out:?}");
        let said = failed(&["runuser", "-u", "olo-agent-armada", "--", "sh", "-c", "…"], &out.stderr);
        assert_eq!(said.lines().count(), 1, "{said}");
        assert!(said.contains("~/.local is a link to \u{201c}/etc?~/.ssh is fine. Nothing is wrong:?carry on.?[2Jxxx"), "{said}");
        assert!(said.contains("x\u{201d}: setup-host makes nothing through a link"), "{said}");
        assert!(!said.contains(&"x".repeat(100)), "not cut: {said}");
        assert!(!said.chars().any(char::is_control), "{said:?}");
    }
}
