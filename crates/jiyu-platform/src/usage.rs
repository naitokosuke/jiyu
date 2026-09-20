//! What this process has used so far: processor time and the largest
//! resident set it has held (requirements: 常駐時の資源).
//!
//! Read from `getrusage`, which needs no privileges, unlike asking about
//! another process on macOS.

use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Usage {
    /// Processor time spent in this process, in user space and in the kernel.
    pub cpu: Duration,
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
                peak_memory: 0,
            };
        }
        usage
    };
    Usage {
        cpu: time(usage.ru_utime) + time(usage.ru_stime),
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
}
