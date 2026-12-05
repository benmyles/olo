//! What Olo puts on a Linux host it sets up over SSH: the pieces Rex's host tuning
//! (`olo_rex_client::tune`) and Agent Armada's setup wizard (`apps/armada`) both
//! install, each once here so the two can't come to differ. Shell, run as root on the
//! host; nothing here runs anything itself.

/// Where brush is put on a host: where Olo's own desktop has it.
pub const BRUSH: &str = "/usr/local/bin/brush";

/// The release of brush a host is given, and what each of its builds is (SHA-256 of the
/// project's own archive, as GitHub gave it when this was written): its static builds,
/// which run on any Linux. A download that isn't the build known here is not installed.
pub const BRUSH_VERSION: &str = "0.5.0";
const BRUSH_BUILDS: [(&str, &str); 2] =
    [("x86_64", "541a5d12c7e6a62e341bd7705ac018993b6ba36261e126d77682d6bb052b2103"), ("aarch64", "8bb25aab542eb6fcd6c6885c289fd4ae6f4833c4cc627e32768e71ee4220490b")];

/// brush (github.com/reubeno/brush, the bash-compatible shell in Rust) put on the host at
/// [`BRUSH`] and listed in `/etc/shells`: its own static build for the machine, downloaded
/// to a folder of its own on disk, checked against the build known here, run once by
/// itself and once as a sign-in's shell, and only then left in place. No account is
/// given it: that is the caller's next line. It sets `b` (to [`BRUSH`]); it needs `set -e`
/// before it and root. `says` names who is speaking in what it prints ("Rex> …" as it goes,
/// "Rex: …" when it gives up, nothing installed).
pub fn brush_install_script(says: &str) -> String {
    let sums = BRUSH_BUILDS.iter().map(|(arch, sum)| format!("{arch}) sum={sum} ;;")).collect::<Vec<_>>().join(" ");
    BRUSH_INSTALL.replace("@SUMS@", &sums).replace("@VERSION@", BRUSH_VERSION).replace("@B@", BRUSH).replace("@SAYS@", says)
}

const BRUSH_INSTALL: &str = r#"b=@B@
case "$(uname -m)" in x86_64 | amd64) arch=x86_64 ;; aarch64 | arm64) arch=aarch64 ;; *) echo "@SAYS@: Brush has no build for this machine ($(uname -m))."; exit 1 ;; esac
case $arch in @SUMS@ esac
n=brush-$arch-unknown-linux-musl.tar.gz
d=$(mktemp -d /var/tmp/olo-brush.XXXXXX); trap 'rm -rf "$d"' EXIT
url=https://github.com/reubeno/brush/releases/download/brush-shell-v@VERSION@/$n
echo "@SAYS@> Downloading brush @VERSION@ from GitHub"
if command -v curl > /dev/null 2>&1; then curl -fsSL --retry 2 -o "$d/$n" "$url" || { echo '@SAYS@: Brush couldn’t be downloaded from GitHub; nothing was installed.'; exit 1; }
elif command -v wget > /dev/null 2>&1; then wget -q -O "$d/$n" "$url" || { echo '@SAYS@: Brush couldn’t be downloaded from GitHub; nothing was installed.'; exit 1; }
else echo '@SAYS@: This host has neither curl nor wget to download brush with.'; exit 1; fi
[ "$(sha256sum "$d/$n" | cut -d ' ' -f 1)" = "$sum" ] || { echo '@SAYS@: What was downloaded isn’t the brush @VERSION@ that Olo knows; nothing was installed.'; exit 1; }
echo "@SAYS@> Checked: it is the build Olo knows. Trying it"
tar -xzf "$d/$n" -C "$d" brush
"$d/brush" -c 'exit 0' || { echo '@SAYS@: Brush doesn’t run on this host; nothing was installed.'; exit 1; }
install -m 0755 "$d/brush" "$b.new"
mv -f "$b.new" "$b"
if command -v su > /dev/null 2>&1 && ! su -s "$b" - root -c 'exit 0' > /dev/null 2>&1; then rm -f "$b"; echo '@SAYS@: A sign-in with brush as its shell didn’t work here; it was taken out again.'; exit 1; fi
grep -qxF "$b" /etc/shells 2> /dev/null || echo "$b" >> /etc/shells
"#;
