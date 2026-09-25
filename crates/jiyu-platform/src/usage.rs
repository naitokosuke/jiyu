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
///
/// The resident set is read first and the peak second, because `jiyu doctor`
/// prints the two on one line in whole megabytes and the other way round a
/// growing process runs ahead of the peak it just recorded: measured at
/// 49 152–81 920 bytes in this crate's own test binary, which at a megabyte
/// boundary prints a peak below the resident set beside it. It narrows that
/// line; it does not make the pair one snapshot, which is why the tests below
/// hold each reading to its own question rather than to the other (#196).
pub fn of_this_process() -> Usage {
    let resident_memory = resident_memory();
    // SAFETY: getrusage fills the struct it is given and has no other effect.
    let usage = unsafe {
        let mut usage: libc::rusage = std::mem::zeroed();
        if libc::getrusage(libc::RUSAGE_SELF, &raw mut usage) != 0 {
            return Usage {
                cpu: Duration::ZERO,
                resident_memory,
                peak_memory: 0,
            };
        }
        usage
    };
    Usage {
        cpu: time(usage.ru_utime) + time(usage.ru_stime),
        resident_memory,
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

    /// How far past its own high-water mark the process is pushed: enough
    /// that both readings move well clear of the tens of kilobytes a test
    /// binary drifts by while it warms up.
    const GROWTH: u64 = 8 * 1024 * 1024;

    /// How much of that a reading has to show. Half, so a page the kernel
    /// accounts for on its own schedule cannot fail the test.
    const GROWTH_SEEN: u64 = GROWTH / 2;

    /// A ceiling on what the test will map, so that a peak left behind by
    /// something else in this binary becomes a readable failure rather than
    /// a mapping of that size.
    const MOST: u64 = 512 * 1024 * 1024;

    /// Each reading is held to its own question, not to the other one. They
    /// are taken at two instants from two kernel counters, so
    /// `resident <= peak` is not a fact about one snapshot: reading the peak
    /// second only made a growing process's 49–80 KB disagreement rarer, and
    /// a test resting on that came back as the flake that teaches people to
    /// re-run rather than to read (#196).
    ///
    /// What is true of the pair is what this module claims of it: both are
    /// answered here, the resident set is what the process holds now, and
    /// the peak keeps the busiest moment after the pages have gone back to
    /// the machine. So this fails if `resident_memory` were the peak
    /// repeated, or `peak_memory` the resident set under another name.
    ///
    /// Every claim it makes is about one reading or about two readings of
    /// the same counter, never one counter against the other.
    #[test]
    fn each_memory_reading_answers_its_own_question() {
        let idle = of_this_process();
        assert!(idle.resident_memory > 0, "no resident set was read");
        assert!(idle.peak_memory > 0, "no peak was read");

        // A high-water mark only moves when the process is busier than it
        // has ever been, so the mapping has to clear the peak rather than
        // merely be large. How far there is to go is startup's business and
        // differs by an order of magnitude — nothing at all on the Mac this
        // was written on, 57 MB on GitHub Actions' Linux runner, where 8 MB
        // of pages moved the resident set and left the peak exactly where it
        // was — so it is measured rather than assumed.
        let past_the_peak = idle.peak_memory.saturating_sub(idle.resident_memory) + GROWTH;
        assert!(
            past_the_peak <= MOST,
            "the peak is {} bytes above the resident set, so this would map {past_the_peak} bytes \
             to get past it: something else in this binary has been far busier than this test",
            idle.peak_memory.saturating_sub(idle.resident_memory)
        );
        let pages = MappedPages::touched(usize::try_from(past_the_peak).expect("fits in a mapping"));
        let busy = of_this_process();
        assert!(
            busy.resident_memory >= idle.resident_memory + GROWTH_SEEN,
            "the resident set did not follow {past_the_peak} bytes of touched pages: {} then {}",
            idle.resident_memory,
            busy.resident_memory
        );
        assert!(
            busy.peak_memory >= idle.peak_memory + GROWTH_SEEN,
            "the peak did not take in the busiest moment: {} then {}",
            idle.peak_memory,
            busy.peak_memory
        );

        drop(pages);
        let after = of_this_process();
        assert!(
            after.resident_memory + GROWTH_SEEN <= busy.resident_memory,
            "the resident set did not come down once the pages were given back: {} then {}",
            busy.resident_memory,
            after.resident_memory
        );
        assert!(
            after.peak_memory >= busy.peak_memory,
            "the peak came back down, so it is not a high-water mark: {} then {}",
            busy.peak_memory,
            after.peak_memory
        );
    }

    /// Pages the kernel really hands out and really takes back, so that a
    /// test can watch the resident set come down again. A `Vec` will not do:
    /// whether the allocator returns freed pages to the machine is its own
    /// business, and it usually keeps them.
    struct MappedPages {
        base: *mut libc::c_void,
        len: usize,
    }

    impl MappedPages {
        /// `len` bytes, every page written to so the kernel has to back it.
        fn touched(len: usize) -> Self {
            // SAFETY: a private anonymous mapping at an address the kernel
            // picks, so it overlaps nothing this process already holds.
            let base = unsafe {
                libc::mmap(
                    std::ptr::null_mut(),
                    len,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_PRIVATE | libc::MAP_ANON,
                    -1,
                    0,
                )
            };
            assert_ne!(base, libc::MAP_FAILED, "{len} bytes could not be mapped");
            // 4 KB is the smallest page either platform uses, so stepping by
            // it touches every page on both.
            for offset in (0..len).step_by(4096) {
                // SAFETY: offset is inside the mapping, which is writable.
                unsafe { base.cast::<u8>().add(offset).write(1) };
            }
            Self { base, len }
        }
    }

    impl Drop for MappedPages {
        fn drop(&mut self) {
            // SAFETY: this unmaps the mapping this type made, once.
            let unmapped = unsafe { libc::munmap(self.base, self.len) };
            assert_eq!(unmapped, 0, "the mapping could not be given back");
        }
    }
}
