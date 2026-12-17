//! Files another program has open (Windows).
//!
//! On Windows a file someone else holds can refuse an operation that Unix
//! always allows: an antivirus scanner, the search indexer or a sync tool
//! (Dropbox, OneDrive) opens each file soon after it is written, for a few
//! milliseconds or, when it is busy, for some hundreds. Replacing that file by a rename is then
//! answered "Access is denied" (5) or "used by another process" (32), and the
//! same call made a moment later works. [`patiently`] makes it again a
//! bounded number of times and answers the last error when it keeps failing,
//! so a folder that truly refuses is still an error, a little later.
//!
//! What counts as held is narrow ([`Held`]): everything else (no such file, a
//! full disk) is answered at once, and off Windows everything is.

use std::io;
use std::time::Duration;

/// The waits between one try and the next: nine tries over about 2.5 seconds.
const WAITS_MS: [u64; 8] = [10, 20, 40, 80, 160, 320, 640, 1280];

const ERROR_ACCESS_DENIED: i32 = 5;
const ERROR_SHARING_VIOLATION: i32 = 32;
const ERROR_LOCK_VIOLATION: i32 = 33;

/// Which refusals of an operation may be another program's open file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Held {
    /// Opening, reading or writing a file: a sharing or lock violation. Access
    /// denied is not one of them, as there it means what it says.
    Opening,
    /// Renaming over a file: those two, and access denied, which is what a
    /// rename is answered when the file it replaces is open elsewhere.
    Replacing,
}

impl Held {
    /// Whether the Windows error `code` may be a file held for a moment.
    fn names(self, code: i32) -> bool {
        match code {
            ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION => true,
            ERROR_ACCESS_DENIED => self == Held::Replacing,
            _ => false,
        }
    }

    /// Whether `e` may be. Never off Windows, where the codes mean other
    /// things (5 is an I/O error on Linux) and an open file refuses nothing.
    fn caused(self, e: &io::Error) -> bool {
        cfg!(windows) && e.raw_os_error().is_some_and(|code| self.names(code))
    }
}

/// Do `op` (blocking), again after a short wait for as long as a held file
/// refuses it, at most nine times over about 2.5 seconds; the last error
/// when it never worked. `op` must be safe to repeat after it failed.
pub(super) fn patiently<T>(held: Held, op: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    again_while(|e| held.caused(e), std::thread::sleep, op)
}

/// [`patiently`]'s loop, with what may pass and how to wait given to it.
fn again_while<T>(may_pass: impl Fn(&io::Error) -> bool, mut wait: impl FnMut(Duration), mut op: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    for ms in WAITS_MS {
        match op() {
            Err(e) if may_pass(&e) => wait(Duration::from_millis(ms)),
            answer => return answer,
        }
    }
    op()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refused(code: i32) -> io::Error {
        io::Error::from_raw_os_error(code)
    }

    /// `again_while` for a rename on Windows, over an `op` that fails with
    /// `code` the first `times` times: what it answered, how often it tried
    /// and how long it waited.
    fn run(code: i32, times: usize) -> (io::Result<()>, usize, Duration) {
        let (mut tries, mut waited) = (0, Duration::ZERO);
        let answer = again_while(
            |e| e.raw_os_error().is_some_and(|c| Held::Replacing.names(c)),
            |d| waited += d,
            || {
                tries += 1;
                if tries <= times { Err(refused(code)) } else { Ok(()) }
            },
        );
        (answer, tries, waited)
    }

    #[test]
    fn a_file_held_for_a_moment_is_tried_again() {
        for code in [ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION, ERROR_LOCK_VIOLATION] {
            let (answer, tries, waited) = run(code, 3);
            assert!(answer.is_ok(), "{code}");
            assert_eq!((tries, waited), (4, Duration::from_millis(70)), "{code}");
        }
    }

    #[test]
    fn a_lasting_refusal_is_answered_after_a_bounded_wait() {
        let (answer, tries, waited) = run(ERROR_ACCESS_DENIED, usize::MAX);
        assert_eq!(answer.unwrap_err().raw_os_error(), Some(ERROR_ACCESS_DENIED));
        assert_eq!((tries, waited), (9, Duration::from_millis(2550)));
    }

    #[test]
    fn any_other_error_is_answered_at_once() {
        const ERROR_FILE_NOT_FOUND: i32 = 2;
        let (answer, tries, waited) = run(ERROR_FILE_NOT_FOUND, usize::MAX);
        assert!(answer.is_err());
        assert_eq!((tries, waited), (1, Duration::ZERO));
    }

    #[test]
    fn access_denied_is_a_held_file_only_to_a_rename() {
        assert!(Held::Replacing.names(ERROR_ACCESS_DENIED));
        assert!(!Held::Opening.names(ERROR_ACCESS_DENIED));
        assert!(Held::Opening.names(ERROR_SHARING_VIOLATION));
        assert_eq!(Held::Replacing.caused(&refused(ERROR_ACCESS_DENIED)), cfg!(windows));
    }
}
