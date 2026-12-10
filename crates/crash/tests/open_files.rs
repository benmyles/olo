//! A program held to a login's 1,024 open files raises itself to what
//! its account may have, as far as Olo's number
//! (`olo_crash::raise_open_files`, which `install` does first). In a
//! process of its own: the limit is the process's.

use olo_crash::{OPEN_FILES_LIMIT, open_files_to_start};

/// What a program starts with, wherever its hard limit is: raised to
/// it as far as Olo's number, never past it (a container's runtime
/// gives a billion, Docker's 1,073,741,816, which no process here can
/// be given to try: raising a hard limit needs root), never lowered.
/// Olo Doctor's fix gives the running programs the same.
#[test]
fn a_program_starts_with_olos_number_at_most() {
    assert_eq!(open_files_to_start(1024, 524_288), 524_288);
    assert_eq!(open_files_to_start(1024, 1_073_741_816), OPEN_FILES_LIMIT);
    assert_eq!(open_files_to_start(2_000_000, 4_194_304), 2_000_000);
}

#[test]
fn the_limit_is_raised_to_the_most_allowed() {
    let mut limit = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    // SAFETY: getrlimit writes `limit`.
    assert_eq!(unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) }, 0);
    let hard = limit.rlim_max;
    if hard == libc::RLIM_INFINITY || hard <= 256 {
        eprintln!("skipped: this account's hard limit is {hard}");
        return;
    }
    // As a login gives it.
    limit.rlim_cur = 256;
    // SAFETY: setrlimit reads `limit`; lowering a soft limit needs no privilege.
    assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &limit) }, 0);
    // (Olo's number, where this account may have more.)
    let start = hard.min(OPEN_FILES_LIMIT);
    assert_eq!(olo_crash::raise_open_files(), Some((256, start)));
    // SAFETY: getrlimit writes `limit`.
    assert_eq!(unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) }, 0);
    assert_eq!((limit.rlim_cur, limit.rlim_max), (start, hard));
    // Nothing to do the second time; and `install` does it too.
    assert_eq!(olo_crash::raise_open_files(), Some((start, start)));
    limit.rlim_cur = 300;
    // SAFETY: as above.
    assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &limit) }, 0);
    olo_crash::install();
    // SAFETY: getrlimit writes `limit`.
    assert_eq!(unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) }, 0);
    assert_eq!(limit.rlim_cur, start);
}
