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

/// Generated sudoers drop-in for the dedicated `olo-agent-armada` account. (With it, every
/// agent the account runs has root: no agent's run keeps it from `sudo` since ARMADA-HOST-15.)
pub fn sudoers_dropin(user: &str) -> String {
    format!("# Olo Agent Armada's agents' account: with this, every agent it runs has root\n{user} ALL=(ALL) NOPASSWD: ALL\n")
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

/// Execute (or dry-run print) full host provisioning for `olo-agent-armada`.
/// Does NOT grant passwordless sudo unless `allow_sudo == true` is explicitly opted into.
pub fn setup_host(user: &str, authorized_pubkeys: &[String], bin_path: &str, allow_sudo: bool, dry_run: bool) -> Result<String, String> {
    let home = format!("/home/{user}");
    let sudoers = sudoers_dropin(user);
    let unit = systemd_unit_content(user, bin_path);
    let tpl_unit = systemd_template_unit_content(bin_path);

    if dry_run {
        let sudo_step = if allow_sudo {
            format!("2. Validate & install `/etc/sudoers.d/{user}` via `visudo -cf`:\n{sudoers}")
        } else {
            "2. Sudoers drop-in SKIPPED (least-privilege default; pass `--allow-sudo` only if explicitly required).".into()
        };
        return Ok(format!(
            "=== Dry-run plan for user `{user}` (zero touch to existing Olo Rex) ===\n\
             1. Create system/login user `{user}` with home `{home}` if missing.\n\
             {sudo_step}\n\
             3. Install `{bin_path}` and symlink `{home}/.local/bin/oa -> {bin_path}`.\n\
             4. Append {} public key(s) to `{home}/.ssh/authorized_keys` (0600).\n\
             5. Install `/etc/systemd/system/olo-armadad.service` and `/etc/systemd/system/olo-armadad@.service`:\n{unit}\n\
             6. Enable & start `olo-armadad.service`.",
            authorized_pubkeys.len()
        ));
    }

    // 1. Create user if absent.
    let exists = Command::new("id").arg(user).status().is_ok_and(|s| s.success());
    if !exists {
        run_checked("sudo", &["useradd", "-m", "-s", "/bin/bash", user])?;
    }

    // (What root copies into place is written first in a folder of this account's alone, made
    // new: by a name known before in `/var/tmp`, another account could make the file first and
    // change it between its writing and root's copy, and root installed its sudoers or units.)
    let staging = Staging::new()?;

    // 2. Write sudoers drop-in ONLY when explicitly requested via `--allow-sudo`.
    if allow_sudo {
        let tmp_sudo = staging.file("sudoers", sudoers.as_bytes())?;
        let valid = Command::new("sudo").args(["visudo", "-cf", &tmp_sudo]).status().map_err(|e| e.to_string())?;
        if !valid.success() {
            return Err("visudo -cf rejected generated sudoers drop-in".into());
        }
        run_checked("sudo", &["install", "-m", "0440", &tmp_sudo, &format!("/etc/sudoers.d/{user}")])?;
    }

    // 3. Install binary and `oa` symlink. Every directory is named, parents first: `install -d`
    //    gives the owner only to those, and a `~/.local` it made on the way to `~/.local/bin`
    //    was root's, where the daemon (its state is `~/.local/state`) could then never start.
    run_checked("sudo", &["install", "-d", "-o", user, "-g", user, "-m", "0755", &format!("{home}/.local"), &format!("{home}/.local/bin"), &format!("{home}/.local/state")])?;
    run_checked("sudo", &["ln", "-sf", bin_path, &format!("{home}/.local/bin/oa")])?;

    // 4. Authorized keys (idempotent append — never clobbers existing keys!).
    if !authorized_pubkeys.is_empty() {
        let ssh_dir = format!("{home}/.ssh");
        let ak_path = format!("{ssh_dir}/authorized_keys");
        run_checked("sudo", &["install", "-d", "-o", user, "-g", user, "-m", "0700", &ssh_dir])?;
        let existing = Command::new("sudo").args(["cat", &ak_path]).output().ok().filter(|o| o.status.success()).map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
        let merged = merge_authorized_keys(&existing, authorized_pubkeys);
        let tmp_ak = staging.file("authorized_keys", merged.as_bytes())?;
        run_checked("sudo", &["install", "-o", user, "-g", user, "-m", "0600", &tmp_ak, &ak_path])?;
    }

    // 5. Systemd units.
    let tmp_u = staging.file("olo-armadad.service", unit.as_bytes())?;
    let tmp_tu = staging.file("olo-armadad@.service", tpl_unit.as_bytes())?;
    run_checked("sudo", &["install", "-m", "0644", &tmp_u, "/etc/systemd/system/olo-armadad.service"])?;
    run_checked("sudo", &["install", "-m", "0644", &tmp_tu, "/etc/systemd/system/olo-armadad@.service"])?;

    run_checked("sudo", &["systemctl", "daemon-reload"])?;
    run_checked("sudo", &["systemctl", "enable", "--now", "olo-armadad.service"])?;

    Ok(format!("Provisioned `{user}` (default={DEFAULT_HOST_USER}) and started olo-armadad.service"))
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

fn run_checked(prog: &str, args: &[&str]) -> Result<(), String> {
    let out = Command::new(prog).args(args).output().map_err(|e| format!("{prog}: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        return Err(format!("`{prog} {}` failed: {err}", args.join(" ")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_valid_systemd_and_sudoers_for_dedicated_and_adopt_modes() {
        let u = systemd_unit_content("olo-agent-armada", "/usr/local/bin/olo-armadad");
        assert!(u.contains("User=olo-agent-armada"));
        assert!(u.contains("KillMode=process"));
        assert!(u.contains("ExecReload=/bin/kill -URG $MAINPID"));

        let tpl = systemd_template_unit_content("/usr/local/bin/olo-armadad");
        assert!(tpl.contains("User=%i"));

        let sd = sudoers_dropin("olo-agent-armada");
        assert!(sd.contains("olo-agent-armada ALL=(ALL) NOPASSWD: ALL"));

        let ak = format_authorized_key("ssh-ed25519 AAAA... alice@x", Some("SHA256:abc"));
        assert!(ak.starts_with("environment=\"OLO_ARMADA_KEY_FP=SHA256:abc\" "));

        let existing = "ssh-ed25519 AAAABBB existing@host\n";
        let merged = merge_authorized_keys(existing, &["ssh-ed25519 AAAABBB duplicate@host".into(), "ssh-ed25519 AAAACCC new@host".into()]);
        assert_eq!(merged.lines().count(), 2);
        assert!(merged.contains("existing@host"));
        assert!(merged.contains("new@host"));
    }
}
