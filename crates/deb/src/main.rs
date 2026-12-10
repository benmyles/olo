//! `olo-deb`: Olo's Debian packages from the release's staged trees.
//!
//!   olo-deb --stage OLO --wallpapers OLO --version V --arch MACHINE
//!           --maintainer "NAME <EMAIL>" --mtime SECONDS --out DIR
//!
//! OLO is a staged `olo/` (tools/release.sh's); the wallpapers' is
//! optional. V is the package's version (Debian's ordering). Writes
//! `olo_V_ARCH.deb` and `olo-wallpapers_V_all.deb` in DIR and prints
//! their paths.

use olo_deb::{DEPENDS, Package, UBUNTU_ONLY_DEPENDS, deb_arch, olo_entries, wallpaper_entries, write};
use std::path::PathBuf;

fn option(args: &[String], flag: &str) -> Option<String> {
    args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1)).cloned()
}

fn run(args: &[String]) -> Result<(), String> {
    let need = |flag: &str| option(args, flag).ok_or_else(|| format!("{flag} is needed"));
    let stage = PathBuf::from(need("--stage")?);
    let version = need("--version")?;
    let machine = need("--arch")?;
    let arch = deb_arch(&machine).ok_or_else(|| format!("no Debian architecture for {machine}"))?;
    let maintainer = need("--maintainer")?;
    let mtime: u64 = need("--mtime")?.parse().map_err(|_| "--mtime is seconds since the epoch".to_owned())?;
    let out = PathBuf::from(need("--out")?);
    let err = |e: std::io::Error| e.to_string();
    let olo = Package {
        name: "olo".into(),
        version: version.clone(),
        arch: arch.into(),
        maintainer: maintainer.clone(),
        depends: DEPENDS.iter().map(|(_, d)| *d).chain(UBUNTU_ONLY_DEPENDS.iter().copied()).map(str::to_owned).collect(),
        recommends: vec!["olo-wallpapers".into()],
        section: "x11".into(),
        summary: "desktop for Linux in the spirit of BeOS".into(),
        description: "Olo is a Wayland desktop written in Rust: its window server, its\nkits and its apps. This package puts Olo Desktop on the login\nscreen's session menu.".into(),
        entries: olo_entries(&stage).map_err(err)?,
        level: 19,
    };
    println!("{}", write(&olo, &out, mtime).map_err(err)?.display());
    if let Some(walls) = option(args, "--wallpapers") {
        let walls = Package {
            name: "olo-wallpapers".into(),
            version,
            arch: "all".into(),
            maintainer,
            depends: Vec::new(),
            recommends: Vec::new(),
            section: "x11".into(),
            summary: "wallpapers of the Olo desktop".into(),
            description: "The wallpaper pack of the Olo desktop: its pictures, previews and tiles.".into(),
            entries: wallpaper_entries(&PathBuf::from(walls)).map_err(err)?,
            level: 3,
        };
        println!("{}", write(&walls, &out, mtime).map_err(err)?.display());
    }
    Ok(())
}

fn main() {
    olo_crash::install();
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Err(e) = run(&args) {
        eprintln!("olo-deb: {e}");
        std::process::exit(1);
    }
}
