//! `oa` — Agent & operator CLI entrypoint for Olo Agent Armada.

fn main() {
    olo_crash::install();
    let args: Vec<String> = std::env::args().skip(1).collect();
    std::process::exit(olo_armadad::cli::run_from_args(args));
}
