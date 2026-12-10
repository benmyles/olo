# Olo as a Debian package (not built)

**Not built.** A proposal for Ben to agree, change or turn down before any
code is written. It covers a `.deb` of Olo for Debian 13 and Ubuntu 26.04,
published beside the Fedora release.

## What Olo assumes today

1. **Where Olo is installed.** The Installer unpacks the release into the
   person's home (`~/.local/bin`, `apps/installer/src/plan.rs`). The
   session upgrades itself into the folder its own program is in
   (`exe().parent()`, `crates/session/src/lib.rs`; `upgrade::Watcher`,
   `crates/session/src/upgrade.rs`), by `olo-release install`.
2. **The C library.** The release is built in a Fedora 44 container
   (`tools/release-image/Dockerfile`), and its programs link Fedora's
   glibc and libraries. They need a glibc at least as new as Fedora 44's.
3. **Packages.** What Olo needs is a list of Fedora names
   (`olo_doctor::needs::PACKAGES`), installed through PackageKit, which a
   minimal Fedora gets from dnf first (`olo_system::packages::bootstrap`).
4. **Software apps.** Updates and parts of Doctor speak dnf
   (`crates/system/src/dnf.rs`); the Installer can add RPM Fusion and
   refuses anything but Fedora 44 or newer (`plan::unsuitable`).
5. **PAM.** `data/pam/olo-login` and `olo-login-greeter` include Fedora's
   `password-auth`, `system-auth` and `postlogin`, and call
   `pam_selinux`. Debian has `common-auth`, `common-account`,
   `common-password` and `common-session`, and no SELinux by default.
6. **Size.** The wallpapers are an archive of their own because GitHub
   takes no file of 2 GiB or more (`tools/release.sh`).

The udev rules, systemd units, sysusers and tmpfiles files carry over;
only their paths under `/usr/lib` are checked again.

## Proposal

### Two packages, built on Debian

- `olo_VERSION_ARCH.deb`: the programs, `share/olo` and `system/`, laid
  out under `/usr` (`/usr/bin`, `/usr/share/olo`, `/usr/lib/udev/rules.d`,
  `/usr/lib/systemd/system`, `/usr/lib/sysusers.d`, `/usr/lib/tmpfiles.d`,
  `/etc/pam.d`, `/usr/share/wayland-sessions`).
- `olo-wallpapers_VERSION_all.deb`: `share/olo/wallpapers`, which `olo`
  recommends.

They are built in a Debian 13 container (`tools/release-image/` gets a
`Dockerfile.debian`), the oldest system the `.deb` is for, so its
programs link Debian's glibc. That is a second release build: the Fedora
build stays as it is.

The `.deb` is written by Rust code in the tree (a small `olo-deb` tool:
an `ar` archive of `debian-binary`, `control.tar.zst` and
`data.tar.zst`), not by `dpkg-deb`, as Olo does its work in process.
`tools/release.sh` calls it after staging `olo/`, from the same staged
tree it packs into `olo-VERSION-ARCH.tar.zst`.

VERSION follows Debian's ordering: `2026.12.10~gCOMMIT` (the release's
date and commit, as in `0.1.0~alpha.2506` of the Rex package, AGENT-NOTES).

### Dependencies

`Depends:` lists the Debian names of `PACKAGES`, kept beside the Fedora
ones in `olo_doctor::needs` (a `DEBIAN_PACKAGES` table, one Fedora name
to one or more Debian names) so Doctor checks the same list the package
declares. A test builds the control file and checks every Fedora name
has a Debian one.

### Upgrades through apt

A program under `/usr` belongs to dpkg: the session must not write over
it. Where Olo was installed by the package (a marker,
`/usr/share/olo/installed-by`, holding `deb`), the session's release
watcher is off (`Watcher::new(…, releases: false)`), and Deskbar's tray
offers nothing. Upgrades come from apt.

The apt repository is a signed flat repository (`Release`, `InRelease`,
`Packages`) published with each release, on GitHub Pages of the
project's or as release files. Its signing key is the project's, kept by
Ben; the first install is a `.deb` that adds the repository and its key
(`olo-archive-keyring`), as other projects do.

Open question for Ben: whether an apt repository is wanted at all. If
not, the `.deb` installs once and later releases are installed by hand.

### Updates, Doctor and the Installer on Debian

- **Updates** speaks dnf. On Debian it is not shown (its desktop entry
  is left out of the package), until it learns
  apt or PackageKit's generic calls. Proposed: hide it in this change;
  apt support is later work.
- **Doctor** skips its dnf checks and RPM Fusion on Debian, and checks
  `DEBIAN_PACKAGES` with dpkg's database (`/var/lib/dpkg/status`, read
  in process).
- **The Installer** is not used: apt is the installer. It keeps refusing
  anything but Fedora.

### PAM

The package ships Debian's own `olo-login` and `olo-login-greeter`
(`data/pam/debian/`), using `@include common-auth` and the rest, with
`pam_olo_keyring` where Fedora's files have it, and no `pam_selinux`.

## Tests

Each would catch a fault a person would meet:

1. The `.deb` installs into a Debian 13 container (`apt install
   ./olo_…deb`), and `olo-session --version` and `olo-app-server
   --version` run: catches a missing dependency or a glibc mismatch.
2. `dpkg --contents` of the package matches the staged tree: catches a
   file left out of the package.
3. With the marker present, the session offers no release: catches the
   session writing over dpkg's files.

## What this asks of a release

- A Debian 13 build beside the Fedora one: about twice the build time of
  `tools/publish-release.sh`.
- Two more files on each GitHub release (under the 2 GiB limit each).
- If apt is chosen, the repository's files and a signing key.

## Not in this proposal

- Ubuntu versions before 26.04 and Debian before 13.
- An apt back end for Updates.
- Other distributions' packages (Arch, openSUSE).
