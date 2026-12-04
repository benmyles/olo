//! `olo-factoryd` multicall host binary:
//! - When invoked as `of` (via symlink), executes the `of` CLI directly.
//! - When invoked as `olo-factoryd daemon` (or with no args), starts the host daemon.
//! - Otherwise dispatches any `of` / `quic-bridge` / `setup-host` subcommand.

use std::path::Path;

fn main() {
    olo_crash::install();
    tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::from_default_env().add_directive("olo_factory=info".parse().unwrap())).with_writer(std::io::stderr).init();

    let mut raw_args = std::env::args();
    let argv0 = raw_args.next().unwrap_or_default();
    let args: Vec<String> = raw_args.collect();

    let invoked_as_of = Path::new(&argv0).file_name().and_then(|n| n.to_str()).is_some_and(|n| n == "of");

    let code = if invoked_as_of {
        olo_factoryd::cli::run_from_args(args)
    } else if args.is_empty() {
        olo_factoryd::cli::run_from_args(vec!["daemon".into()])
    } else {
        olo_factoryd::cli::run_from_args(args)
    };
    std::process::exit(code);
}
