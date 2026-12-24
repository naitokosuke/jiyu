#![cfg(target_os = "linux")]

use std::io;

use jiyu_platform::{limit_open_files, systemd};

#[allow(
    clippy::undocumented_unsafe_blocks,
    reason = "getrlimit writes only the rlimit it is given"
)]
fn open_files_limit() -> u64 {
    let mut rlimit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    assert_eq!(
        unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &raw mut rlimit) },
        0
    );
    rlimit.rlim_cur
}

#[test]
fn the_open_files_limit_is_set_and_set_back() {
    let before = open_files_limit();
    let lower = before - 1;
    limit_open_files(lower).unwrap();
    assert_eq!(open_files_limit(), lower);
    limit_open_files(before).unwrap();
    assert_eq!(open_files_limit(), before);
}

#[test]
fn a_copy_that_is_not_there_is_no_copy_and_a_path_through_a_file_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("jiyu");
    std::fs::write(&source, b"binary").unwrap();
    assert!(!systemd::is_copy_of(&dir.path().join("missing"), &source).unwrap());

    let through_a_file = source.join("copy");
    let err = systemd::is_copy_of(&through_a_file, &source).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::NotADirectory);
    let err = systemd::remove_binary(&through_a_file).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::NotADirectory);
    assert!(!systemd::remove_binary(&dir.path().join("missing")).unwrap());
}
