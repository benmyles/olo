//! olo-camera-switch: the computer's own cameras off or on, for every
//! program at once (`olo_system::camera`). Run as root by
//! `olo-camera@off.service` and `olo-camera@on.service`, which Olo's
//! polkit rule lets the person at the computer start (a laptop's camera
//! key, through app_server); both installed by Olo Doctor. It takes one
//! word, `off` or `on`, and nothing else.

use std::{path::Path, process::ExitCode};

fn main() -> ExitCode {
    let on = match std::env::args().nth(1).as_deref() {
        Some("on") => true,
        Some("off") => false,
        _ => {
            eprintln!("usage: olo-camera-switch off|on");
            return ExitCode::from(2);
        }
    };
    let word = if on { "on" } else { "off" };
    match olo_system::camera::switch(Path::new("/sys"), on) {
        Ok(done) => {
            // (Each camera by itself: one that failed is named, and the
            // service fails with it.)
            let mut failed = false;
            for c in &done {
                match &c.result {
                    Ok(()) => println!("{}: turned {word}", c.name),
                    Err(e) => {
                        eprintln!("{}: not turned {word}: {e}", c.name);
                        failed = true;
                    }
                }
            }
            if failed { ExitCode::FAILURE } else { ExitCode::SUCCESS }
        }
        Err(e) => {
            eprintln!("can't read the cameras: {e}");
            ExitCode::FAILURE
        }
    }
}
