//! Static musl builds of `olo-diskbackup-host` (`x86_64` and `aarch64`),
//! embedded by `build.rs` and deployed to Rex hosts by Olo Rex Client.

pub struct Build {
    pub machines: &'static [&'static str],
    pub bytes: &'static [u8],
}

/// Content hash of the carried host builds, used as the installed filename
/// suffix (`olo-diskbackup-host-<ID>`) so Rex detects updates precisely.
pub const ID: &str = env!("OLO_DISKBACKUP_HOST_ID");

pub fn builds() -> Vec<Build> {
    vec![
        Build { machines: &["x86_64", "amd64"], bytes: include_bytes!(env!("OLO_DISKBACKUP_HOST_X86_64")) },
        Build { machines: &["aarch64", "arm64"], bytes: include_bytes!(env!("OLO_DISKBACKUP_HOST_AARCH64")) },
    ]
}

/// Static binary matching the remote host's `uname -m`, or `None` if unsupported
/// or built without `zig`.
pub fn for_machine(machine: &str) -> Option<&'static [u8]> {
    builds().into_iter().find(|b| b.machines.contains(&machine.trim())).map(|b| b.bytes).filter(|b| !b.is_empty())
}

/// Whether at least one host build is embedded.
pub fn carried() -> bool {
    builds().iter().any(|b| !b.bytes.is_empty())
}
