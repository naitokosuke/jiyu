//! OS-specific boundaries and their macOS and Linux implementations.

use std::io::{self, Write as _};
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};

pub mod browser;
pub mod bundle;
pub mod desktop;
pub mod enclave;
pub mod hosts;
pub mod launchd;
pub mod listen;
pub mod mdns;
pub mod notify;
pub mod paths;
pub mod private;
pub mod resolver;
pub mod service;
#[cfg(target_os = "linux")]
pub mod systemd;
pub mod trust;
pub mod usage;

/// Real user ID of the current process.
pub fn current_uid() -> u32 {
    // SAFETY: getuid has no preconditions and cannot fail.
    unsafe { libc::getuid() }
}

pub fn limit_open_files(limit: u64) -> io::Result<()> {
    let mut rlimit = open_files()?;
    rlimit.rlim_cur = limit;
    set_open_files(&rlimit)
}

pub fn raise_open_files(ceiling: u64) -> io::Result<u64> {
    let mut rlimit = open_files()?;
    let wanted = ceiling.min(rlimit.rlim_max);
    if rlimit.rlim_cur < wanted {
        rlimit.rlim_cur = wanted;
        set_open_files(&rlimit)?;
    }
    Ok(rlimit.rlim_cur)
}

#[allow(
    clippy::undocumented_unsafe_blocks,
    reason = "getrlimit writes only the rlimit it is given"
)]
fn open_files() -> io::Result<libc::rlimit> {
    let mut rlimit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &raw mut rlimit) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(rlimit)
}

#[allow(
    clippy::undocumented_unsafe_blocks,
    reason = "setrlimit reads only the rlimit it is given"
)]
fn set_open_files(rlimit: &libc::rlimit) -> io::Result<()> {
    if unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, rlimit) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(target_os = "macos")]
pub fn rename_this_process(title: &str) {
    use std::ffi::{c_char, c_int};

    unsafe extern "C" {
        fn _NSGetArgc() -> *mut c_int;
        fn _NSGetArgv() -> *mut *mut *mut c_char;
        fn _NSGetEnviron() -> *mut *mut *mut c_char;
    }

    unsafe fn end_of(start: *mut c_char) -> *mut c_char {
        let mut at = start;
        // SAFETY: the string ends in a NUL, which stops this.
        unsafe {
            while *at != 0 {
                at = at.add(1);
            }
            at.add(1)
        }
    }

    // SAFETY: the pointers are libSystem's own, and the strings they point
    // at are the ones the kernel laid out for this process at `exec`.
    unsafe {
        let argc = usize::try_from(*_NSGetArgc()).unwrap_or(0);
        let argv = *_NSGetArgv();
        let environ = *_NSGetEnviron();
        let start = *argv;
        assert!(!start.is_null() && argc > 0, "a process has a command line");
        let mut end = start;
        for i in 0..argc {
            let word = *argv.add(i);
            if !word.is_null() {
                end = end.max(end_of(word));
            }
        }
        let mut i = 0;
        while !(*environ.add(i)).is_null() {
            end = end.max(end_of(*environ.add(i)));
            i += 1;
        }
        let size = usize::try_from(end.offset_from(start)).unwrap_or(0);
        assert!(size > title.len(), "the title has to fit in the region");
        std::ptr::write_bytes(start, 0, size);
        std::ptr::copy_nonoverlapping(title.as_ptr().cast::<c_char>(), start, title.len());
    }
}

/// Escapes text going into one of the property lists jiyu writes, so that
/// a path holding `&` or `<` stays a path. Quotes need no escaping because
/// nothing here is written as an attribute.
pub(crate) fn escape_xml(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Reverses [`escape_xml`]. The ampersand is undone last, so that a path
/// that really holds `&lt;` comes back as it went in.
pub(crate) fn unescape_xml(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

pub(crate) const TEE: &str = "/usr/bin/tee";

pub(crate) fn sudo_tee(path: &Path) -> Command {
    let mut command = Command::new("/usr/bin/sudo");
    command.arg(TEE).arg(path);
    command
}

/// Hands `input` to `command` on its standard input and waits for it.
/// Standard output goes nowhere: `tee` would only echo the input back.
/// Standard error is the caller's to decide, because `sudo` asks for the
/// password there.
pub(crate) fn feed(command: &mut Command, input: &[u8]) -> io::Result<ExitStatus> {
    let mut child = command.stdin(Stdio::piped()).stdout(Stdio::null()).spawn()?;
    // The pipe closes at the end of this statement, before the wait, or a
    // child that reads to the end of its input would never get there.
    let written = child
        .stdin
        .take()
        .expect("the child was given a pipe for its standard input")
        .write_all(input);
    let status = child.wait()?;
    match written {
        Err(err) if err.kind() != io::ErrorKind::BrokenPipe => Err(err),
        _ => Ok(status),
    }
}

#[cfg(test)]
pub(crate) fn args(command: &Command) -> Vec<String> {
    command
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_child_that_stops_reading_early_is_answered_by_its_exit_status() {
        let input = vec![b'x'; 1 << 20];
        let status = super::feed(std::process::Command::new("sh").args(["-c", "exit 3"]), &input)
            .expect("the exit status, not the write that could not finish");
        assert_eq!(status.code(), Some(3));

        let status = super::feed(&mut std::process::Command::new("cat"), &input).unwrap();
        assert!(status.success(), "a child that reads it all is fed it all");
    }

    #[test]
    fn escaping_a_path_for_a_plist_round_trips() {
        for path in ["/opt/homebrew/bin/jiyu", "/Users/a/R&D/<x>/jiyu", "/a/&amp;/jiyu"] {
            assert_eq!(super::unescape_xml(&super::escape_xml(path)), path);
        }
        assert!(!super::escape_xml("/a/R&D/jiyu").contains("R&D"));
    }

    #[test]
    fn raising_the_open_files_never_lowers_them_and_stops_at_the_hard_limit() {
        let before = super::open_files().unwrap();
        assert_eq!(super::raise_open_files(0).unwrap(), before.rlim_cur);
        let wanted = before.rlim_cur.saturating_add(1);
        assert_eq!(
            super::raise_open_files(wanted).unwrap(),
            wanted.min(before.rlim_max)
        );
        let after = super::open_files().unwrap();
        assert_eq!(after.rlim_cur, wanted.min(before.rlim_max));
        assert_eq!(after.rlim_max, before.rlim_max);
    }
}

#[cfg(test)]
mod properties {
    use proptest::prelude::*;

    use super::*;

    proptest! {
        #![proptest_config(ProptestConfig { cases: 256, ..ProptestConfig::default() })]

        #[test]
        fn escaped_text_holds_no_markup_and_reads_back_as_it_was(
            text in "(\\PC|&lt;|&gt;|&amp;|[&<>]){0,30}",
        ) {
            let escaped = escape_xml(&text);
            prop_assert!(!escaped.contains(['<', '>']));
            prop_assert_eq!(unescape_xml(&escaped), text);
        }
    }
}
