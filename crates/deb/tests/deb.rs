//! The packages as dpkg reads them: a staged tree made into a `.deb`,
//! then asked of `dpkg-deb` (where this computer has it).

use std::path::Path;
use std::process::Command;

fn stage(root: &Path) -> std::path::PathBuf {
    let olo = root.join("olo");
    for d in ["bin", "share/olo/icons", "system/session", "system/udev"] {
        std::fs::create_dir_all(olo.join(d)).unwrap();
    }
    for b in ["olo-session", "olo-app-server", "oa", "pam_olo_keyring.so", "libpam_olo_face.so", "olo-scx-lavd.debug"] {
        std::fs::write(olo.join("bin").join(b), b"\x7fELF").unwrap();
    }
    std::fs::write(olo.join("share/olo/icons/a.svg"), "<svg/>").unwrap();
    std::fs::write(olo.join("system/session/olo.desktop"), "[Desktop Entry]\nName=Olo Desktop\nExec=olo-session\n").unwrap();
    std::fs::write(olo.join("system/udev/70-olo-displays.rules"), "# rule\n").unwrap();
    std::fs::write(olo.join("VERSION"), "2026.12.10-1f9511a1\n").unwrap();
    std::fs::write(olo.join("LICENSE"), "MIT\n").unwrap();
    olo
}

fn dpkg_deb(args: &[&str]) -> Option<String> {
    let out = Command::new("dpkg-deb").args(args).output().ok()?;
    assert!(out.status.success(), "dpkg-deb {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    Some(String::from_utf8(out.stdout).unwrap())
}

/// dpkg takes the package, and its files are where an installed Olo
/// looks for them: a package dpkg refuses, or a program or the session
/// entry or the marker left out, is caught here.
#[test]
fn dpkg_reads_the_package_and_its_files_are_in_place() {
    let dir = std::path::PathBuf::from(format!("/var/tmp/olo-deb-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let olo = stage(&dir);
    let out = Command::new(env!("CARGO_BIN_EXE_olo-deb"))
        .args(["--stage", olo.to_str().unwrap(), "--version", "2026.12.10.120000+g1f9511a1~ubuntu26.04", "--arch", "x86_64"])
        .args(["--maintainer", "Test <test@example.invalid>", "--mtime", "1765368000", "--out", dir.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let deb = dir.join("olo_2026.12.10.120000+g1f9511a1~ubuntu26.04_amd64.deb");
    assert!(deb.is_file());
    let Some(info) = dpkg_deb(&["--field", deb.to_str().unwrap(), "Package", "Version", "Architecture", "Depends"]) else {
        eprintln!("no dpkg-deb here: the package isn't checked");
        return std::fs::remove_dir_all(&dir).unwrap();
    };
    assert!(info.contains("Package: olo\n") && info.contains("Architecture: amd64\n"), "{info}");
    assert!(info.contains("libwayland-server0") && info.contains("fonts-noto-cjk") && info.contains("libxkbcommon0"), "{info}");
    let files = dpkg_deb(&["--contents", deb.to_str().unwrap()]).unwrap();
    for f in [
        "usr/bin/olo-session",
        "usr/bin/oa",
        "usr/bin/libpam_olo_face.so",
        "usr/lib/olo/pam_olo_keyring.so",
        "usr/share/olo/icons/a.svg",
        "usr/share/olo/version",
        "usr/share/olo/installed-by",
        "usr/share/wayland-sessions/olo.desktop",
        "usr/lib/udev/rules.d/70-olo-displays.rules",
    ] {
        assert!(files.lines().any(|l| l.ends_with(&format!(" {f}"))), "{f} missing:\n{files}");
    }
    assert!(!files.contains("olo-scx-lavd.debug"), "{files}");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Every package Olo Doctor says Olo needs has its Debian name in the
/// package's Depends: a need added for Fedora alone would leave the
/// .deb installing without it.
#[test]
fn every_need_has_a_debian_name() {
    let needs = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps/doctor/src/needs.rs")).unwrap();
    let list = needs.split("pub const PACKAGES").nth(1).unwrap().split("];").next().unwrap();
    let fedora: Vec<&str> = list.lines().map(str::trim).filter(|l| l.starts_with('"')).map(|l| l.trim_end_matches(',').trim_matches('"')).collect();
    assert!(!fedora.is_empty());
    for name in fedora {
        assert!(olo_deb::DEPENDS.iter().any(|(f, _)| *f == name), "{name} has no Debian name in olo_deb::DEPENDS");
    }
}
