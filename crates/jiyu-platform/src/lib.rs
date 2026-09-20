//! OS-specific boundaries and their macOS and Linux implementations.

pub mod bundle;
pub mod desktop;
pub mod launchd;
pub mod listen;
pub mod notify;
pub mod paths;
pub mod service;
pub mod trust;
pub mod usage;

/// Real user ID of the current process.
pub fn current_uid() -> u32 {
    // SAFETY: getuid has no preconditions and cannot fail.
    unsafe { libc::getuid() }
}
