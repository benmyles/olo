//! Olo's Debian packages, written in process from the release's staged
//! tree (`tools/release.sh`'s `olo/`): `olo`, its programs and data under
//! `/usr`, and `olo-wallpapers`, the wallpaper pack, which `olo`
//! recommends. A `.deb` is an `ar` archive of three members:
//! `debian-binary` ("2.0"), `control.tar.zst` (the control file) and
//! `data.tar.zst` (the files, as paths under `/`).
//!
//! Where an installed Olo came from a package, `share/olo/installed-by`
//! says `deb`: the session then offers no release of its own (dpkg owns
//! the files; apt upgrades them).

use std::fs::File;
use std::io::{self, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

/// The marker under `share/olo` naming what installed Olo.
pub const INSTALLED_BY: &str = "installed-by";

/// What Olo needs, by Fedora's name (`olo_doctor::needs::PACKAGES`), as
/// Ubuntu 26.04 names it: the `olo` package's `Depends`.
pub const DEPENDS: &[(&str, &str)] = &[
    ("libwayland-server", "libwayland-server0"),
    ("libwayland-client", "libwayland-client0"),
    ("mesa-dri-drivers", "libgl1-mesa-dri"),
    ("mesa-vulkan-drivers", "mesa-vulkan-drivers"),
    ("vulkan-loader", "libvulkan1"),
    ("mesa-libEGL", "libegl1, libegl-mesa0"),
    ("mesa-libgbm", "libgbm1"),
    ("libseat", "libseat1"),
    ("libdisplay-info", "libdisplay-info3"),
    ("libinput", "libinput10"),
    ("libwacom", "libwacom9"),
    ("pixman", "libpixman-1-0"),
    ("lua-libs", "liblua5.4-0"),
    ("libgudev", "libgudev-1.0-0"),
    ("kmod-libs", "libkmod2"),
    ("pipewire", "pipewire"),
    ("pipewire-libs", "libpipewire-0.3-0t64"),
    ("wireplumber", "wireplumber"),
    ("xdg-desktop-portal", "xdg-desktop-portal"),
    ("polkit", "polkitd"),
    ("NetworkManager", "network-manager"),
    ("bluez", "bluez"),
    ("upower", "upower"),
    ("accountsservice", "accountsservice"),
    ("google-noto-sans-cjk-vf-fonts", "fonts-noto-cjk"),
];

/// What Olo's programs link that Fedora's every desktop has, so its list
/// doesn't name it, and Ubuntu's minimal install doesn't: found by `ldd`
/// on every program, installed from the package in a clean Ubuntu 26.04
/// (2026-12-10: 41 programs, `olo-app-server` among them, wanted
/// `libxkbcommon.so.0`).
pub const UBUNTU_ONLY_DEPENDS: &[&str] = &["libxkbcommon0"];

/// Debian's name for a machine (`uname -m`'s).
pub fn deb_arch(machine: &str) -> Option<&'static str> {
    match machine {
        "x86_64" => Some("amd64"),
        "aarch64" => Some("arm64"),
        _ => None,
    }
}

/// One file of a package: where it comes from, where it goes (a path
/// under `/`, without the leading slash) and its mode.
#[derive(Debug, Clone)]
pub enum Source {
    File(PathBuf),
    Bytes(Vec<u8>),
    Symlink(String),
}

#[derive(Debug, Clone)]
pub struct Entry {
    pub to: String,
    pub from: Source,
    pub mode: u32,
}

/// A package's control fields and files.
#[derive(Debug, Clone)]
pub struct Package {
    pub name: String,
    pub version: String,
    pub arch: String,
    pub maintainer: String,
    pub depends: Vec<String>,
    pub recommends: Vec<String>,
    pub section: String,
    pub summary: String,
    pub description: String,
    pub entries: Vec<Entry>,
    /// zstd's level for the files: 19 for programs, 3 for pictures,
    /// which are compressed already (as tools/release.sh packs them).
    pub level: i32,
}

fn walk(dir: &Path, to: &str, mode: u32, out: &mut Vec<Entry>) -> io::Result<()> {
    let mut names: Vec<_> = std::fs::read_dir(dir)?.collect::<Result<_, _>>()?;
    names.sort_by_key(|e| e.file_name());
    for e in names {
        let name = e.file_name().to_string_lossy().into_owned();
        let target = format!("{to}/{name}");
        let kind = e.file_type()?;
        if kind.is_dir() {
            walk(&e.path(), &target, mode, out)?;
        } else if kind.is_symlink() {
            let link = std::fs::read_link(e.path())?;
            out.push(Entry { to: target, from: Source::Symlink(link.to_string_lossy().into_owned()), mode: 0o777 });
        } else {
            out.push(Entry { to: target, from: Source::File(e.path()), mode });
        }
    }
    Ok(())
}

/// The files of the `olo` package, from a staged `olo/`, laid out as an
/// upgrade lays them out under a prefix (`olo_release::place_prefix`),
/// with `/usr` for the prefix: the programs and face unlock's PAM module
/// in `usr/bin`, the keyring's PAM module in `usr/lib/olo`, the data in
/// `usr/share/olo`. Beside them: the login screen's session entry, the
/// udev rules, the licence, and the marker that dpkg installed it.
pub fn olo_entries(olo: &Path) -> io::Result<Vec<Entry>> {
    let mut out = Vec::new();
    let mut bins: Vec<_> = std::fs::read_dir(olo.join("bin"))?.collect::<Result<_, _>>()?;
    bins.sort_by_key(|e| e.file_name());
    for e in bins {
        let name = e.file_name().to_string_lossy().into_owned();
        let to = if name == "pam_olo_keyring.so" {
            format!("usr/lib/olo/{name}")
        } else if (name.starts_with("olo-") && !name.contains('.')) || name == "oa" || name == "libpam_olo_face.so" {
            format!("usr/bin/{name}")
        } else {
            continue;
        };
        out.push(Entry { to, from: Source::File(e.path()), mode: 0o755 });
    }
    walk(&olo.join("share/olo"), "usr/share/olo", 0o644, &mut out)?;
    let version = std::fs::read_to_string(olo.join("VERSION"))?;
    out.push(Entry { to: "usr/share/olo/version".into(), from: Source::Bytes(format!("{}\n", version.trim()).into_bytes()), mode: 0o644 });
    out.push(Entry { to: format!("usr/share/olo/{INSTALLED_BY}"), from: Source::Bytes(b"deb\n".to_vec()), mode: 0o644 });
    out.push(Entry { to: "usr/share/wayland-sessions/olo.desktop".into(), from: Source::File(olo.join("system/session/olo.desktop")), mode: 0o644 });
    let mut rules: Vec<_> = std::fs::read_dir(olo.join("system/udev"))?.collect::<Result<_, _>>()?;
    rules.sort_by_key(|e| e.file_name());
    for e in rules {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.ends_with(".rules") {
            out.push(Entry { to: format!("usr/lib/udev/rules.d/{name}"), from: Source::File(e.path()), mode: 0o644 });
        }
    }
    out.push(Entry { to: "usr/share/doc/olo/copyright".into(), from: Source::File(olo.join("LICENSE")), mode: 0o644 });
    Ok(out)
}

/// The files of the `olo-wallpapers` package, from the staged
/// wallpapers' `olo/`.
pub fn wallpaper_entries(olo: &Path) -> io::Result<Vec<Entry>> {
    let mut out = Vec::new();
    walk(&olo.join("share/olo/wallpapers"), "usr/share/olo/wallpapers", 0o644, &mut out)?;
    Ok(out)
}

fn size_of(e: &Entry) -> io::Result<u64> {
    Ok(match &e.from {
        Source::File(p) => std::fs::metadata(p)?.len(),
        Source::Bytes(b) => b.len() as u64,
        Source::Symlink(_) => 0,
    })
}

fn control(p: &Package) -> io::Result<String> {
    let mut size = 0u64;
    for e in &p.entries {
        size += size_of(e)?.div_ceil(1024);
    }
    let mut c = format!("Package: {}\nVersion: {}\nArchitecture: {}\nMaintainer: {}\nInstalled-Size: {size}\n", p.name, p.version, p.arch, p.maintainer);
    if !p.depends.is_empty() {
        c += &format!("Depends: {}\n", p.depends.join(", "));
    }
    if !p.recommends.is_empty() {
        c += &format!("Recommends: {}\n", p.recommends.join(", "));
    }
    c += &format!("Section: {}\nPriority: optional\nHomepage: https://olo-desktop.com/\nDescription: {}\n", p.section, p.summary);
    for line in p.description.lines() {
        c += if line.trim().is_empty() { " .\n".to_owned() } else { format!(" {line}\n") }.as_str();
    }
    Ok(c)
}

fn header(size: u64, mode: u32, kind: tar::EntryType, mtime: u64) -> tar::Header {
    let mut h = tar::Header::new_gnu();
    h.set_entry_type(kind);
    h.set_size(size);
    h.set_mode(mode);
    h.set_uid(0);
    h.set_gid(0);
    h.set_username("root").ok();
    h.set_groupname("root").ok();
    h.set_mtime(mtime);
    h
}

/// A tar of `entries` (and the folders above them, each once), zstd
/// compressed, into `out`.
fn data_tar(entries: &[Entry], mtime: u64, level: i32, out: File) -> io::Result<()> {
    let mut enc = zstd::Encoder::new(BufWriter::new(out), level)?;
    enc.multithread(std::thread::available_parallelism().map_or(1, |n| n.get() as u32))?;
    let mut t = tar::Builder::new(enc);
    let mut dirs = std::collections::BTreeSet::new();
    for e in entries {
        let mut parent = String::from(".");
        let parts: Vec<&str> = e.to.split('/').collect();
        for part in &parts[..parts.len() - 1] {
            parent = format!("{parent}/{part}");
            if dirs.insert(parent.clone()) {
                let mut h = header(0, 0o755, tar::EntryType::Directory, mtime);
                t.append_data(&mut h, format!("{parent}/"), io::empty())?;
            }
        }
        let path = format!("./{}", e.to);
        match &e.from {
            Source::File(p) => {
                let f = File::open(p)?;
                let mut h = header(f.metadata()?.len(), e.mode, tar::EntryType::Regular, mtime);
                t.append_data(&mut h, &path, f)?;
            }
            Source::Bytes(b) => {
                let mut h = header(b.len() as u64, e.mode, tar::EntryType::Regular, mtime);
                t.append_data(&mut h, &path, b.as_slice())?;
            }
            Source::Symlink(target) => {
                let mut h = header(0, 0o777, tar::EntryType::Symlink, mtime);
                t.append_link(&mut h, &path, target)?;
            }
        }
    }
    t.into_inner()?.finish()?.flush()
}

fn control_tar(control: &str, mtime: u64) -> io::Result<Vec<u8>> {
    let mut t = tar::Builder::new(zstd::Encoder::new(Vec::new(), 19)?);
    let mut d = header(0, 0o755, tar::EntryType::Directory, mtime);
    t.append_data(&mut d, "./", io::empty())?;
    let mut h = header(control.len() as u64, 0o644, tar::EntryType::Regular, mtime);
    t.append_data(&mut h, "./control", control.as_bytes())?;
    t.into_inner()?.finish()
}

/// One `ar` member: its 60-byte header, its bytes, and a newline after an
/// odd length.
fn ar_member(out: &mut impl Write, name: &str, mtime: u64, size: u64, body: &mut impl Read) -> io::Result<()> {
    writeln!(out, "{name:<16}{mtime:<12}{:<6}{:<6}{:<8}{size:<10}`", 0, 0, "100644")?;
    let copied = io::copy(body, out)?;
    if copied != size {
        return Err(io::Error::other(format!("{name}: {copied} bytes, not {size}")));
    }
    if size % 2 == 1 {
        out.write_all(b"\n")?;
    }
    Ok(())
}

/// Write `p` as `NAME_VERSION_ARCH.deb` in `out_dir`; its path. `mtime`
/// is every file's time (the release's: the same tree makes the same
/// package).
pub fn write(p: &Package, out_dir: &Path, mtime: u64) -> io::Result<PathBuf> {
    let deb = out_dir.join(format!("{}_{}_{}.deb", p.name, p.version.replace(':', "%3a"), p.arch));
    let data = out_dir.join(format!(".{}.data.tar.zst", p.name));
    data_tar(&p.entries, mtime, p.level, File::create(&data)?)?;
    let control = control_tar(&control(p)?, mtime)?;
    let mut out = BufWriter::new(File::create(&deb)?);
    out.write_all(b"!<arch>\n")?;
    ar_member(&mut out, "debian-binary", mtime, 4, &mut &b"2.0\n"[..])?;
    ar_member(&mut out, "control.tar.zst", mtime, control.len() as u64, &mut control.as_slice())?;
    let size = std::fs::metadata(&data)?.len();
    ar_member(&mut out, "data.tar.zst", mtime, size, &mut File::open(&data)?)?;
    out.flush()?;
    std::fs::remove_file(&data)?;
    Ok(deb)
}
