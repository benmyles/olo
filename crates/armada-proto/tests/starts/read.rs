//! For the tests of each crate of the daemon's, which includes it (`#[path]`; kept out of
//! `src`, whose files it reads): what in a crate's own code starts a program, or makes one to
//! start, other than by `olo_armada_proto::fds::command`. A program the daemon starts takes
//! nothing of its descriptors only where it is made there; one started otherwise while the
//! daemon hands itself to its next build would take every terminal's, each agent's sockets
//! and the people's socket. Read from the sources, by each crate's own tests, which
//! `tools/dev/test-changed` runs wherever a crate changed (nothing here runs clippy).

use std::path::Path;

/// What starts a program, or makes one: a `Command` made by hand, a fork, an exec.
const STARTS: [&str; 10] = ["Command::new(", "fork(", "posix_spawn", "libc::exec", "fexecve(", "execveat", "SYS_clone", "SYS_execve", "CommandExt::exec(", "clone3"];

/// Every line of `crate_dir`'s `src` that starts a program other than by `fds::command`, as
/// `FILE: LINE` (its path from the crate's folder, the line trimmed), files in order of their
/// paths. A file's tests (from its `mod tests {` on) and its comments are not read.
pub fn starts_otherwise(crate_dir: &Path) -> Vec<String> {
    let mut files = Vec::new();
    let mut dirs = vec![crate_dir.join("src")];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                dirs.push(path);
            } else if path.extension().is_some_and(|e| e == "rs") {
                files.push(path);
            }
        }
    }
    files.sort();
    let mut found = Vec::new();
    for path in files {
        let text = std::fs::read_to_string(&path).unwrap();
        for line in text.lines().map(str::trim).take_while(|l| !l.ends_with("mod tests {")).filter(|l| !l.starts_with("//")) {
            if STARTS.iter().any(|s| line.contains(s)) {
                found.push(format!("{}: {line}", path.strip_prefix(crate_dir).unwrap().display()));
            }
        }
    }
    found
}
