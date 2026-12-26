//! Every Olo program installs the crash report first thing: each file
//! with a program's `main` in apps/ and crates/ (not tests, benches,
//! examples or build scripts) calls `olo_crash::install()` before
//! anything else; but for the programs Rex puts on a far host, which run
//! there and not under Olo, whose reports would be written in a folder
//! nobody reads (`ON_A_HOST`).

use std::path::{Path, PathBuf};

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(read) = std::fs::read_dir(dir) else { return };
    for e in read.flatten() {
        let p = e.path();
        let name = e.file_name().to_string_lossy().into_owned();
        if p.is_dir() {
            if !matches!(name.as_str(), "target" | "tests" | "benches" | "examples" | "vendor" | "node_modules") && !name.starts_with('.') {
                walk(&p, out);
            }
        } else if name.ends_with(".rs") && name != "build.rs" {
            out.push(p);
        }
    }
}

/// Programs that run on a host Rex reaches, not under Olo: the typing
/// helper, Token Manager's own, and the DiskBackup host service there.
const ON_A_HOST: [&str; 3] = ["crates/rex-link/src/main.rs", "crates/pool/src/bin/olo-pool-host.rs", "crates/diskbackup/src/bin/olo-diskbackup-host.rs"];

/// Programs whose main does one thing that must come before anything is
/// set up, then installs the report before anything else.
///
/// Agent Armada's daemon hands one mode to other code: it is also each
/// sandbox's first process (`sandbox-init`, the init of the sandbox's own
/// process namespace), which forks before any thread, and which the
/// report's handlers would open to an agent's `kill -ABRT 1` and its
/// journal to the host's.
///
/// olo-session takes the pipe olo-login started it with
/// (`olo_system::fds::exec_failed`). It knows the pipe only by its number,
/// which could name another file once the program has opened one, and
/// `install` opens the journal's socket where stderr goes nowhere.
const INIT_FIRST: [(&str, &str); 2] = [
    (
        "apps/armadad/src/main.rs",
        r#"let mut first = std::env::args().skip(1);
           if matches!(first.next().as_deref(), Some("agent-init" | "sandbox-init")) {
               let rest: Vec<String> = first.collect();
               std::process::exit(olo_armada_pty::init::main(&rest));
           }"#,
    ),
    ("crates/session/src/main.rs", "let failed = unsafe { olo_system::fds::exec_failed() };"),
];

/// Skip a block comment, including any comments nested inside it.
fn after_comment(mut text: &str) -> Option<&str> {
    let mut depth = 1;
    while depth > 0 {
        text = &text[text.find(['/', '*'])?..];
        if let Some(rest) = text.strip_prefix("*/") {
            depth -= 1;
            text = rest;
        } else if let Some(rest) = text.strip_prefix("/*") {
            depth += 1;
            text = rest;
        } else {
            text = &text[1..];
        }
    }
    Some(text)
}

/// Read the words, quoted names and punctuation in the opening statements.
fn tokens(mut text: &str) -> impl Iterator<Item = &str> {
    std::iter::from_fn(move || {
        loop {
            text = text.trim_start();
            if text.starts_with("//") {
                text = text.split_once('\n')?.1;
            } else if let Some(rest) = text.strip_prefix("/*") {
                text = after_comment(rest)?;
            } else {
                break;
            }
        }
        let word = |c: char| c.is_alphanumeric() || c == '_';
        let len = match text.chars().next()? {
            '"' => text[1..].find('"')? + 2,
            c if word(c) => text.find(|c| !word(c)).unwrap_or(text.len()),
            c => c.len_utf8(),
        };
        let (token, rest) = text.split_at(len);
        text = rest;
        Some(token)
    })
}

/// A program's main starts at the left margin. Some library helpers
/// called main take arguments, and test modules have indented functions.
fn main_body(text: &str) -> Option<impl Iterator<Item = &str>> {
    let (at, _) = text.match_indices("fn main()").find(|(i, _)| matches!(text[..*i].rsplit('\n').next(), Some("" | "pub ")))?;
    let mut body = tokens(&text[at..]);
    body.find(|&token| token == "{")?;
    Some(body)
}

fn installs_first<'a>(mut body: impl Iterator<Item = &'a str>, init: &str) -> bool {
    tokens(init).chain(tokens("olo_crash::install();")).all(|expected| body.next() == Some(expected))
}

#[test]
fn every_program_installs_it_first() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut files = Vec::new();
    walk(&root.join("apps"), &mut files);
    walk(&root.join("crates"), &mut files);
    let mut mains = 0;
    let mut missing = Vec::new();
    let mut unseen = std::collections::BTreeMap::from(INIT_FIRST);
    for f in files {
        let text = std::fs::read_to_string(&f).unwrap();
        let Some(body) = main_body(&text) else { continue };
        mains += 1;
        let rel = f.strip_prefix(&root).unwrap_or(&f).display().to_string();
        if ON_A_HOST.contains(&rel.as_str()) {
            continue;
        }
        let init = unseen.remove(rel.as_str()).unwrap_or_default();
        if !installs_first(body, init) {
            missing.push(rel);
        }
    }
    assert!(mains >= 49, "only {mains} programs found: the walk is wrong");
    assert!(unseen.is_empty(), "did not check main in {:?}", unseen.keys());
    assert!(missing.is_empty(), "these programs' main doesn't start with olo_crash::install(): {missing:?}");
}

#[test]
fn the_first_statement_can_share_a_line_with_the_brace() {
    for header in ["fn main()", "pub fn main() -> std::process::ExitCode"] {
        let check = |body: &str| installs_first(main_body(&format!("{header} {{ {body} }}")).unwrap(), "");
        assert!(check("olo_crash::install(); run();"));
        assert!(check("/* before */ olo_crash::install(); // first\n run();"));
        assert!(!check("run();\n olo_crash::install();"));
        assert!(!check("/* olo_crash::install(); */ run();"));
    }
    assert!(main_body("pub fn main(args: &[String]) -> i32 { 0 }").is_none());
    assert!(main_body("mod test {\n    fn main() {}\n}").is_none());
}

#[test]
fn only_the_allowed_startup_code_can_precede_install() {
    for (_, init) in INIT_FIRST {
        let check = |body: &str| installs_first(main_body(&format!("pub fn main() {{ {body} }}")).unwrap(), init);
        assert!(check(&format!("/* tracing /* nested */ */ {init} // set_var\nolo_crash::install(); /* done */")));
        assert!(!check(&format!("extra();\n{init}\nolo_crash::install();")));
        assert!(!check(&format!("{init}\nextra(); olo_crash::install();")));
        assert!(!check(&format!("{init}\n}}\nfn later() {{ olo_crash::install();")));
    }
}
