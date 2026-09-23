//! What this process has used so far: processor time, the resident set it
//! holds now, and the largest it has ever held (requirements: 常駐時の資源).
//!
//! Read from this process itself, which needs no privileges, unlike asking
//! about another process on macOS. The daemon reads its own and reports it
//! through the control API, which is how `jiyu doctor` can say what the
//! resident daemon is costing.
//!
//! The two memory readings answer different questions and the requirement
//! asks the first of them:
//!
//! - the resident set is what the daemon holds at the moment it is asked,
//!   which is 常駐セットサイズ
//! - the peak is a high-water mark that never comes back down, so it keeps
//!   whatever the busiest moment since startup cost — a first scan that
//!   read every process, a table loaded and rebuilt — long after the pages
//!   have gone back to the machine
//!
//! Both are reported: the peak alone would fail a daemon for a moment it
//! has recovered from, and the resident set alone would hide that moment
//! entirely.

use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Usage {
    /// Processor time spent in this process, in user space and in the kernel.
    pub cpu: Duration,
    /// The resident set this process holds now, in bytes. Zero where the
    /// platform does not answer.
    pub resident_memory: u64,
    /// The largest resident set this process has held, in bytes.
    pub peak_memory: u64,
}

/// What this process has used since it started.
pub fn of_this_process() -> Usage {
    // SAFETY: getrusage fills the struct it is given and has no other effect.
    let usage = unsafe {
        let mut usage: libc::rusage = std::mem::zeroed();
        if libc::getrusage(libc::RUSAGE_SELF, &raw mut usage) != 0 {
            return Usage {
                cpu: Duration::ZERO,
                resident_memory: resident_memory(),
                peak_memory: 0,
            };
        }
        usage
    };
    Usage {
        cpu: time(usage.ru_utime) + time(usage.ru_stime),
        resident_memory: resident_memory(),
        // macOS reports bytes, Linux kilobytes.
        peak_memory: peak_memory(usage.ru_maxrss),
    }
}

fn time(value: libc::timeval) -> Duration {
    let seconds = u64::try_from(value.tv_sec).unwrap_or(0);
    let micros = u32::try_from(value.tv_usec).unwrap_or(0);
    Duration::new(seconds, micros.saturating_mul(1_000))
}

fn peak_memory(max_rss: libc::c_long) -> u64 {
    let value = u64::try_from(max_rss).unwrap_or(0);
    if cfg!(target_os = "macos") {
        value
    } else {
        value.saturating_mul(1024)
    }
}

/// The resident set this process holds now.
///
/// `getrusage` cannot answer this — `ru_maxrss` is the high-water mark —
/// so each platform is asked in its own way. Neither call needs privileges
/// for the process making it, which is the whole reason the daemon is the
/// one that reports its own usage.
#[cfg(target_os = "macos")]
fn resident_memory() -> u64 {
    // SAFETY: proc_taskinfo is plain data, so zeroes are a valid value.
    let mut info = unsafe { std::mem::zeroed::<libc::proc_taskinfo>() };
    let Ok(size) = libc::c_int::try_from(size_of::<libc::proc_taskinfo>()) else {
        return 0;
    };
    let Ok(pid) = libc::pid_t::try_from(std::process::id()) else {
        return 0;
    };
    // SAFETY: the buffer is one whole `proc_taskinfo`, as the call is told.
    let read = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTASKINFO,
            0,
            std::ptr::from_mut(&mut info).cast(),
            size,
        )
    };
    if read < size { 0 } else { info.pti_resident_size }
}

/// The second field of `/proc/self/statm`: resident pages.
#[cfg(not(target_os = "macos"))]
fn resident_memory() -> u64 {
    let Ok(statm) = std::fs::read_to_string("/proc/self/statm") else {
        return 0;
    };
    let Some(pages) = statm
        .split_whitespace()
        .nth(1)
        .and_then(|f| f.parse::<u64>().ok())
    else {
        return 0;
    };
    // SAFETY: sysconf reads a value the kernel fixed at boot.
    let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    pages.saturating_mul(u64::try_from(page_size).unwrap_or(4096))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_process_has_used_time_and_memory() {
        let before = of_this_process();
        // Enough work that the processor time moves.
        let mut sum = 0u64;
        for i in 0..2_000_000u64 {
            sum = sum.wrapping_add(i * i);
        }
        assert!(sum > 0);
        let after = of_this_process();
        assert!(after.cpu >= before.cpu);
        assert!(after.peak_memory > 0);
    }

    /// The resident set is a reading of its own and not the peak repeated:
    /// it is answered on both platforms this runs on, and it is never more
    /// than the high-water mark the same process reports.
    #[test]
    fn the_resident_set_is_read_and_is_within_the_peak() {
        let usage = of_this_process();
        assert!(usage.resident_memory > 0, "no resident set was read");
        assert!(
            usage.resident_memory <= usage.peak_memory,
            "resident {} is over the peak {}",
            usage.resident_memory,
            usage.peak_memory
        );
    }
}
