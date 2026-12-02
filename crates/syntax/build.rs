//! The grammars kept in this crate (`grammars/README.md`: Olo's own, and
//! one whose crate can't be used), compiled in: each one's generated
//! parser, and its scanner where it has one.

use std::path::Path;

fn main() {
    println!("cargo:rerun-if-changed=grammars");
    let mut names: Vec<String> =
        std::fs::read_dir("grammars").expect("grammars").flatten().filter(|e| e.path().join("src/parser.c").is_file()).map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    for name in names {
        let src = Path::new("grammars").join(&name).join("src");
        let mut build = cc::Build::new();
        // (Generated C: its warnings are the generator's, not ours.)
        build.include(&src).file(src.join("parser.c")).std("c11").warnings(false);
        let scanner = src.join("scanner.c");
        if scanner.is_file() {
            build.file(scanner);
        }
        build.compile(&format!("olo-grammar-{name}"));
    }
}
