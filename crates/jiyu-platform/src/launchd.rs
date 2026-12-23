//! Receiving listening sockets that launchd bound for the daemon (ADR 0006).
//!
//! A user `LaunchAgent` with a `Sockets` entry gets loopback ports 80 and 443
//! without sudo: launchd binds them and hands the descriptors over. This was
//! confirmed on macOS 27.0 (docs/tech-notes/verification-2026-09.md).

use std::io;
use std::net::TcpListener;

/// Takes the sockets launchd bound under `name` in the job's `Sockets`
/// dictionary. Returns no sockets when the process was not started by
/// launchd or the job has no such entry, so the caller can bind its own.
#[cfg(target_os = "macos")]
pub fn activate_sockets(name: &str) -> io::Result<Vec<TcpListener>> {
    use std::ffi::CString;
    use std::os::fd::FromRawFd;
    use std::os::raw::{c_char, c_int};

    unsafe extern "C" {
        fn launch_activate_socket(name: *const c_char, fds: *mut *mut c_int, count: *mut usize) -> c_int;
    }

    let name = CString::new(name).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    let mut fds: *mut c_int = std::ptr::null_mut();
    let mut count: usize = 0;
    // SAFETY: the pointers are valid for writes; launchd allocates the array.
    let err = unsafe { launch_activate_socket(name.as_ptr(), &raw mut fds, &raw mut count) };
    match err {
        0 => {}
        // Not a launchd job, or no socket of this name.
        libc::ESRCH | libc::ENOENT => return Ok(Vec::new()),
        other => return Err(io::Error::from_raw_os_error(other)),
    }

    let listeners = (0..count)
        .map(|i| {
            // SAFETY: launchd returned `count` descriptors that we now own.
            let listener = unsafe { TcpListener::from_raw_fd(*fds.add(i)) };
            listener.set_nonblocking(true)?;
            Ok(listener)
        })
        .collect();
    // SAFETY: the array was allocated by launchd with malloc.
    unsafe { libc::free(fds.cast()) };
    listeners
}

#[cfg(not(target_os = "macos"))]
pub fn activate_sockets(_name: &str) -> io::Result<Vec<TcpListener>> {
    Ok(Vec::new())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outside_launchd_there_are_no_sockets() {
        assert!(activate_sockets("https").unwrap().is_empty());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_socket_name_holding_a_nul_is_refused() {
        let err = activate_sockets("ht\0tps").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }
}
