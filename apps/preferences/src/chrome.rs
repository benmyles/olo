//! Google Chrome (olo-chrome): which Chrome Olo starts. Olo's own copy is
//! downloaded from Google into the home folder and updated by Olo, and
//! is the only one Olo Passwords works in (Olo lists its extension in
//! Chrome's install folder). The one Google's package installed for the
//! whole computer is updated by the system. olo-chrome asks the first
//! time it starts with no copy of Olo's own and that one there
//! (`chrome.use_installed`); this page changes the answer.

use std::path::Path;

use crate::form::Ui;

/// Where Google's package installs Chrome for the computer (olo-chrome's
/// `install::on_computer`).
const ON_COMPUTER: &str = "/opt/google/chrome/google-chrome";

/// Whether Olo has its own copy (olo-chrome's `install::installed`).
fn own_copy() -> bool {
    olo_xdg::data_dir().join("chrome/current/google-chrome").is_file()
}

pub fn ui(ui: &mut Ui) {
    let on_computer = Path::new(ON_COMPUTER).is_file();
    // (Chosen, and removed since: Olo's own is started.)
    let installed = ui.s.chrome.use_installed && on_computer;
    let own = own_copy();
    ui.bbox("Chrome Olo Starts", |ui| {
        ui.radio("Olo’s own copy", !installed, |s| s.chrome.use_installed = false);
        ui.note(if own {
            "In your home folder. Olo updates it every day, and Olo Passwords works in it."
        } else {
            "Not downloaded yet: Chrome offers the download when it next starts. Olo updates it every day, and Olo Passwords works in it."
        });
        ui.enabled_if(on_computer, |ui| {
            ui.radio("The one installed on this computer", installed, |s| s.chrome.use_installed = true);
            ui.note(if on_computer {
                "Google’s package, in /opt/google/chrome. Your system keeps it up to date. Olo Passwords doesn’t work in it."
            } else {
                "Google Chrome isn’t installed on this computer."
            });
        });
    });
}
