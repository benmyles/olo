//! Service entry point for systemd's Armada Vault unit.

use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io;
use std::os::linux::net::SocketAddrExt;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{SocketAddr, UnixDatagram, UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use olo_armada_core::{vault_store::VaultStore, vault_wire};

const USER: &str = "olo-agent-armada-vault";
const HOME: &str = "/var/lib/olo-agent-armada-vault";
const UNIT: &[u8] = include_bytes!("../../../data/systemd/olo-agent-armada-vault.service");
const SYSUSERS: &[u8] = include_bytes!("../../../data/sysusers/olo-agent-armada-vault.conf");

/// Set Up runs this fixed operation after the administrator authorizes it. Each published file
/// has its own inode, so a later replacement of the main daemon does not change the Vault.
pub fn provision() -> io::Result<()> {
    // SAFETY: geteuid has no preconditions.
    if unsafe { libc::geteuid() } != 0 {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "An administrator must approve setting up the Vault service."));
    }
    let source = File::open("/proc/self/exe")?;
    let meta = source.metadata()?;
    if !meta.is_file() || meta.uid() != 0 || meta.mode() & 0o022 != 0 {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "Set Up needs the root-owned Armada host program to install the Vault service."));
    }
    let sysusers = Path::new("/etc/sysusers.d/olo-agent-armada-vault.conf");
    publish(sysusers, 0o644, SYSUSERS)?;
    if service_uid()?.is_none() {
        match system_tool("systemd-sysusers").arg(sysusers).status() {
            Ok(status) if status.success() => {}
            Ok(_) => return Err(io::Error::other("systemd-sysusers could not create the Vault account.")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let shell = ["/usr/sbin/nologin", "/sbin/nologin"]
                    .into_iter()
                    .find(|path| Path::new(path).is_file())
                    .ok_or_else(|| io::Error::other("The host has no nologin shell for the Vault account."))?;
                run_system(system_tool("useradd").args(["-r", "-M", "-U", "-d", HOME, "-s", shell, USER]), "Could not create the Vault account.")?;
            }
            Err(e) => return Err(e),
        }
    }
    let uid = service_uid()?.ok_or_else(|| io::Error::other("The Vault account is missing."))?;
    for directory in [HOME, "/run/olo-agent-armada-vault"] {
        match fs::symlink_metadata(directory) {
            Ok(meta) if meta.is_dir() && meta.uid() == uid && meta.mode() & 0o777 == 0o700 => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            _ => return Err(io::Error::new(io::ErrorKind::PermissionDenied, "A Vault directory exists with the wrong owner or permissions.")),
        }
    }
    publish(Path::new("/usr/local/libexec/olo-armada/vault-service"), 0o755, source)?;
    publish(Path::new("/etc/systemd/system/olo-agent-armada-vault.service"), 0o644, UNIT)?;
    run_system(system_tool("systemctl").arg("daemon-reload"), "Could not read the Vault system unit.")?;
    run_system(system_tool("systemctl").args(["enable", "olo-agent-armada-vault.service"]), "Could not enable the Vault system service.")?;
    run_system(system_tool("systemctl").args(["restart", "olo-agent-armada-vault.service"]), "Could not start the Vault system service.")
}

fn service_uid() -> io::Result<Option<u32>> {
    // SAFETY: this runs in the provisioning command before it starts any threads. The C
    // library owns the passwd entry. All its fields are read before another NSS lookup.
    let entry = unsafe { libc::getpwnam(c"olo-agent-armada-vault".as_ptr()).as_ref() };
    let Some(entry) = entry else { return Ok(None) };
    // SAFETY: the non-null passwd entry supplies C strings for the home and shell.
    let dir = unsafe { std::ffi::CStr::from_ptr(entry.pw_dir) };
    let shell = unsafe { std::ffi::CStr::from_ptr(entry.pw_shell) };
    if entry.pw_uid == 0 || dir.to_bytes() != HOME.as_bytes() || !shell.to_bytes().ends_with(b"/nologin") {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "The existing Vault account must be a non-root service account with no login shell."));
    }
    Ok(Some(entry.pw_uid))
}

fn system_tool(name: &str) -> Command {
    let mut command = olo_armada_proto::fds::command(name);
    command.env_clear().env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin").env("LC_ALL", "C");
    command
}

fn run_system(command: &mut Command, failure: &'static str) -> io::Result<()> {
    if command.status()?.success() { Ok(()) } else { Err(io::Error::other(failure)) }
}

fn root_directory(path: &Path) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        root_directory(parent)?;
    }
    if let Err(e) = DirBuilder::new().mode(0o755).create(path)
        && e.kind() != io::ErrorKind::AlreadyExists
    {
        return Err(e);
    }
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_dir() || meta.uid() != 0 || meta.mode() & 0o022 != 0 {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, format!("{} must be a root-owned directory that other accounts cannot write.", path.display())));
    }
    Ok(())
}

fn publish(path: &Path, mode: u32, mut content: impl io::Read) -> io::Result<()> {
    let dir = path.parent().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "The Vault installation path has no parent directory."))?;
    root_directory(dir)?;
    let staged = dir.join(format!(".vault-install-{}", olo_armada_proto::new_id()));
    let mut file = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&staged)?;
    let result = (|| {
        io::copy(&mut content, &mut file)?;
        file.set_permissions(fs::Permissions::from_mode(mode))?;
        file.sync_all()?;
        fs::rename(&staged, path)?;
        File::open(dir)?.sync_all()
    })();
    if result.is_err() {
        let _ = fs::remove_file(&staged);
    }
    result
}

/// The listener starts in the service's private runtime directory. A later change can
/// authorize the daemon there without making the state directory accessible to it.
pub fn run() -> Result<(), String> {
    // SAFETY: these operations affect this process alone. The service opens no secret files
    // until it has set its mask and disabled dumps.
    unsafe {
        if libc::geteuid() == 0 {
            return Err("Run the Vault through the olo-agent-armada-vault system service.".into());
        }
        libc::umask(0o077);
        if libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) != 0 {
            return Err(format!("Could not disable Vault process dumps: {}", io::Error::last_os_error()));
        }
    }
    let state = directory("STATE_DIRECTORY")?;
    let runtime = directory("RUNTIME_DIRECTORY")?;
    let store = VaultStore::open(&state).map_err(|e| e.to_string())?;
    let listener = bind_private(&runtime.join("vault.sock")).map_err(|e| format!("Could not open the Vault socket: {e}"))?;
    notify_ready().map_err(|e| format!("Could not tell systemd that the Vault is ready: {e}"))?;
    for stream in listener.incoming() {
        let stream = stream.map_err(|e| format!("Could not accept a Vault request: {e}"))?;
        let timeout = Some(Duration::from_secs(30));
        if stream.set_read_timeout(timeout).and_then(|()| stream.set_write_timeout(timeout)).is_ok() {
            let _ = vault_wire::serve_one(&store, stream);
        }
    }
    Ok(())
}

fn notify_ready() -> io::Result<()> {
    let Some(path) = std::env::var_os("NOTIFY_SOCKET") else { return Ok(()) };
    let address = match path.as_bytes().strip_prefix(b"@") {
        Some(name) => SocketAddr::from_abstract_name(name)?,
        None => SocketAddr::from_pathname(path)?,
    };
    UnixDatagram::unbound()?.send_to_addr(b"READY=1", &address)?;
    Ok(())
}

fn directory(name: &str) -> Result<PathBuf, String> {
    let dir = std::env::var_os(name).map(PathBuf::from).filter(|p| p.is_absolute()).ok_or_else(|| format!("The Vault system service did not set {name}."))?;
    let meta = fs::symlink_metadata(&dir).map_err(|e| format!("Could not open the Vault directory: {e}"))?;
    // SAFETY: geteuid has no preconditions.
    if !meta.is_dir() || meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o777 != 0o700 {
        return Err(format!("{name} must be owned by the Vault service and have mode 0700."));
    }
    Ok(dir)
}

fn bind_private(path: &Path) -> io::Result<UnixListener> {
    if let Ok(meta) = fs::symlink_metadata(path)
        && meta.file_type().is_socket()
        && UnixStream::connect(path).is_err_and(|e| e.kind() == io::ErrorKind::ConnectionRefused)
    {
        fs::remove_file(path)?;
    }
    let listener = UnixListener::bind(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}
