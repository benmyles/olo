//! `of` — Agent & operator CLI entrypoint for Olo Agent Factory.

fn main() {
    olo_crash::install();
    let args: Vec<String> = std::env::args().skip(1).collect();
    std::process::exit(olo_factoryd::cli::run_from_args(args));
}
