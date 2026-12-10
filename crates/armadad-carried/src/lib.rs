//! Olo Agent Armada's daemon for hosts (`olo-armadad`; `oa` there is the
//! same program by another name), as the app carries it: a build for each
//! kind of host (`build.rs`), static, so that it runs on any Linux of its
//! machine whatever C library is installed there. The app puts it on a
//! host when it sets the host up (`apps/armada/src/host_setup.rs`).
//!
//! It was this computer's own build, or the release's (both linked to
//! this computer's glibc): a host with an older one couldn't run it
//! (Debian 12, Ubuntu 22.04: "version `GLIBC_2.39' not found"), and an
//! arm64 host got none from an x86 desktop.

/// A build of the daemon: the machines it runs on, as `uname -m` and Rust
/// name them, and the program. Empty where it couldn't be built.
pub struct Build {
    pub machines: &'static [&'static str],
    pub bytes: &'static [u8],
}

/// The builds carried. One that couldn't be built is empty, and a host of
/// its kind is set up with another (the app's own, or the release's).
pub const BUILDS: [Build; 2] =
    [Build { machines: &["x86_64", "amd64"], bytes: include_bytes!(env!("OLO_ARMADAD_X86_64")) }, Build { machines: &["aarch64", "arm64"], bytes: include_bytes!(env!("OLO_ARMADAD_AARCH64")) }];

/// This build's name: the same for the same daemons, whatever the app is
/// built for (what a file of one kept on disk is known by).
pub const ID: &str = env!("OLO_ARMADAD_ID");

/// The daemon carried for a host whose machine is `machine`, if one is.
pub fn for_machine(machine: &str) -> Option<&'static [u8]> {
    BUILDS.iter().find(|build| build.machines.contains(&machine)).map(|build| build.bytes).filter(|bytes| !bytes.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What is carried is what `build.rs` built: a static program for each
    /// machine (an ELF file of that machine that names no interpreter),
    /// found by either of the machine's names. A daemon that asks for this
    /// computer's C library is one an older host can't start.
    #[test]
    fn a_static_daemon_is_carried_for_each_kind_of_host() {
        assert_eq!(ID.len(), 16);
        for (name, machine) in [("x86_64", 62u16), ("arm64", 183)] {
            let bytes = for_machine(name).unwrap_or_else(|| panic!("no daemon is carried for {name} hosts"));
            assert!(bytes.len() > 1_000_000, "the daemon for {name} was built");
            assert_eq!(&bytes[..4], b"\x7fELF");
            assert_eq!(u16::from_le_bytes([bytes[18], bytes[19]]), machine, "its machine");
            // (A static program asks for no interpreter: no PT_INTERP.)
            let phoff = u64::from_le_bytes(bytes[32..40].try_into().unwrap()) as usize;
            let (phentsize, phnum) = (u16::from_le_bytes([bytes[54], bytes[55]]) as usize, u16::from_le_bytes([bytes[56], bytes[57]]) as usize);
            let interp = (0..phnum).any(|i| u32::from_le_bytes(bytes[phoff + i * phentsize..phoff + i * phentsize + 4].try_into().unwrap()) == 3);
            assert!(!interp, "the daemon for {name} is static");
        }
        assert!(for_machine("riscv64").is_none());
    }

    /// What goes to a host, and into a release, says nothing of the
    /// computer it was built on: no folder of its builder's is in it
    /// (`build.rs` names them as anybody's).
    #[test]
    fn no_path_of_this_computer_is_in_what_goes_to_a_host() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2).unwrap().display().to_string();
        let mut mine = vec![root];
        mine.extend(["HOME", "CARGO_HOME", "RUSTUP_HOME"].iter().filter_map(|var| std::env::var(var).ok()).filter(|dir| dir.len() > 3));
        // (And the home of the account the release's machines build as, `sam`
        // (tools/dev/armada-vm), whatever this computer's is: a text the daemon carries that
        // names a made-up sam's home fails the release's suite there and passes on every
        // other computer. The Armada skill's example of `oa session import` did, 2026-12-10.)
        mine.push("/home/sam".to_owned());
        for build in &BUILDS {
            for dir in &mine {
                assert!(!build.bytes.windows(dir.len()).any(|w| w == dir.as_bytes()), "the daemon for {:?} holds a path of this computer ({dir})", build.machines);
            }
        }
    }
}
