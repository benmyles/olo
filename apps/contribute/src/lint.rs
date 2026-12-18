//! The layout lint of Contribute's window, in each state it shows.

use olo_kit::lint::{Found, Lint, assert_clean};

use crate::view::{Contribute, LintState};

#[test]
fn ui_lint_window() {
    let mut lint = Lint::new();
    let mut found = Vec::new();
    for state in [
        LintState::Empty,
        LintState::Written,
        LintState::Review,
        LintState::Plan,
        LintState::NoArmada,
        LintState::NoCopy,
        LintState::Refused,
        LintState::SignedOut,
        LintState::Work,
        LintState::AskingWork,
        LintState::WorkFailed,
    ] {
        for f in lint.window(&crate::view::options(), move |cx| Contribute::for_lint(state, cx)) {
            found.push(Found { text: format!("{state:?}: {}", f.text), ..f });
        }
    }
    assert_clean("Contribute's window", &found);
}
