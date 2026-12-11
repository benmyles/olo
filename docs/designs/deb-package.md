# Olo as a Debian package

**Built in part, not released.** A `.deb` of Olo for Ubuntu 26.04, made
by `tools/release.sh` beside the Fedora release's archives. The
proposal's first draft (2026-12-10) aimed at Debian 13 as well; Debian
13's libinput (1.28) has no plugin system, which app_server calls, so
the package is for Ubuntu 26.04 alone.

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

## What is built

### Two packages, built on Ubuntu 26.04

- `olo_VERSION_ARCH.deb`: the programs in `/usr/bin` (face unlock's PAM
  module beside them, where Preferences looks for it), the keyring's PAM
  module in `/usr/lib/olo`, Olo's data in `/usr/share/olo`, the login
  screen's session entry in `/usr/share/wayland-sessions`, the udev rules
  in `/usr/lib/udev/rules.d`, and the licence.
- `olo-wallpapers_VERSION_all.deb`: `share/olo/wallpapers`, which `olo`
  recommends. 1.67 GB, under GitHub's 2 GiB a file.

They are built in an Ubuntu 26.04 container
(`tools/release-image/Dockerfile.ubuntu`), so the programs link Ubuntu's
glibc and libraries: `cargo build --release --workspace`, then
`tools/release.sh`, which writes them when it runs on Ubuntu 26.04. That
is a second release build: the Fedora build stays as it is.

`olo-deb` (`crates/deb`) writes each `.deb` in process: an `ar` archive
of `debian-binary`, `control.tar.zst` and `data.tar.zst`, from the same
staged tree `tools/release.sh` packs into `olo-VERSION-ARCH.tar.zst`.

VERSION is the time, the commit and the Ubuntu,
`2026.12.10.190001+gc59e0d64~ubuntu26.04`: dpkg orders it by the time,
and two releases a day are common.

### Dependencies

`Depends:` is Olo Doctor's list by Ubuntu's names (`UBUNTU` and
`UBUNTU_ONLY` in `apps/doctor/src/needs.rs`, beside the Fedora
`PACKAGES`). olo-deb reads that file as a module, so the package depends
on what Doctor checks without building Doctor. A test fails when a
Fedora need has no Ubuntu name. `UBUNTU_ONLY` holds what every Fedora
desktop has and a minimal Ubuntu doesn't (`libxkbcommon0`).

### Upgrades through apt

A program under `/usr` belongs to dpkg: the session must not write over
it. The package installs `/usr/share/olo/installed-by`, holding `deb`,
and the session's release watcher is then off (`upgrade::Watcher::new`),
so Deskbar's tray offers no GitHub release. Upgrades come from apt, or a
newer `.deb` installed by hand while there is no apt repository.

### Updates, Doctor and the Installer on Ubuntu

- **OS Updates** speaks dnf, so the package leaves `olo-updates` out.
  Olo lists its apps by their programs (`olo_xdg::apps::OUR_APPS`), so
  it isn't shown.
- **Doctor** gates its dnf, PackageKit and RPM Fusion checks on Fedora.
  On Ubuntu, where the package installed Olo, it reads dpkg's record
  (`/var/lib/dpkg/status`, in process) and says which needed package
  isn't installed, with the `apt install` command to run.
  Its other checks look for Olo's programs in `/usr/bin` there
  (`packaged_bin`), unless the person has an Olo of their own in
  `~/.local/bin`.
- **The Installer** is not used: apt is the installer. It keeps refusing
  anything but Fedora.

### Not in the package

The login screen (`olo-login`, its greeter and their PAM files), the
boot splash, and the systemd units, sysusers and tmpfiles files are
Fedora's and stay out: Olo starts from Ubuntu's own login screen (GDM)
through the session entry.

## Tests

1. `tools/dev/deb-install-check DIST` installs the packages with apt in
   a clean Ubuntu 26.04 container and runs `ldd -r` on every program and
   PAM module: catches a dependency the package doesn't name and a glibc
   mismatch, without running anything (2026-12-10: 79, all found).
2. `crates/deb/tests/deb.rs`: `dpkg-deb` reads a built package and finds
   each kind of file where an installed Olo looks for it, without OS
   Updates; every Fedora need has an Ubuntu name.
3. `upgrade::tests::a_packaged_install_is_offered_no_release`: with the
   marker, the session offers no release.
4. Doctor's `needed_packages_missing_on_ubuntu`: a needed package
   missing from dpkg's record is said with apt's command.

## Publishing

`tools/publish-release.sh` step 5b, after Fedora's checks: the workspace
built again in release in the Ubuntu 26.04 image (a target and a Jato
cache of its own, `UBUNTU_JATO_GB` on the release machine's kept disk),
`tools/release.sh` there, then `tools/dev/deb-install-check.sh` in a
clean Ubuntu 26.04. Both packages and their `.sha256` are published with
the release's other files. The Ubuntu build runs after Fedora's, not
beside it, so the machine's memory holds one release build at a time;
it adds a second release build's time to every release.

## Still to do

- **An apt repository, or none.** Ben's decision. A signed flat
  repository (`Release`, `InRelease`, `Packages`) published with each
  release, with a keyring package to add it, would let apt upgrade Olo.
  Without one, each release's `.deb` is installed by hand.

## Not in this work

- Ubuntu versions before 26.04, and Debian.
- An apt back end for OS Updates.
- Other distributions' packages (Arch, openSUSE).
