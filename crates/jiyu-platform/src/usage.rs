//! What this process has used so far: processor time, the resident set it
//! holds now, and the largest it has ever held (requirements: 常駐時の資源).
//!
//! Read from this process itself, which needs no privileges, unlike asking
//! about another process on macOS. The daemon reads its own and reports it
//! through the control API, which is how `jiyu doctor` can say what the
//! resident daemon is costing.

use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Usage {
    pub cpu: Duration,
    pub resident_memory: u64,
    pub peak_memory: u64,
}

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

pub fn of_this_thread_cpu() -> Option<Duration> {
    let mut now = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    #[allow(
        clippy::undocumented_unsafe_blocks,
        reason = "clock_gettime writes the timespec it is given and nothing else"
    )]
    let read = unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &raw mut now) };
    if read != 0 {
        return None;
    }
    Some(Duration::new(
        u64::try_from(now.tv_sec).ok()?,
        u32::try_from(now.tv_nsec).ok()?,
    ))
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

/// `getrusage` cannot answer this — `ru_maxrss` is the high-water mark —
/// so each platform is asked in its own way. Neither call needs privileges
/// for the process making it, which is the whole reason the daemon is the
/// one that reports its own usage.
#[cfg(target_os = "macos")]
fn resident_memory() -> u64 {
    task_info().map_or(0, |info| info.pti_resident_size)
}

#[cfg(target_os = "macos")]
pub fn threads() -> Option<usize> {
    task_info().and_then(|info| usize::try_from(info.pti_threadnum).ok())
}

#[cfg(target_os = "macos")]
fn task_info() -> Option<libc::proc_taskinfo> {
    #[allow(
        clippy::undocumented_unsafe_blocks,
        reason = "proc_taskinfo is plain data, so zeroes are a valid value"
    )]
    let mut info = unsafe { std::mem::zeroed::<libc::proc_taskinfo>() };
    let size = libc::c_int::try_from(size_of::<libc::proc_taskinfo>()).ok()?;
    let pid = libc::pid_t::try_from(std::process::id()).ok()?;
    #[allow(
        clippy::undocumented_unsafe_blocks,
        reason = "the buffer is one whole proc_taskinfo, as the call is told"
    )]
    let read = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTASKINFO,
            0,
            std::ptr::from_mut(&mut info).cast(),
            size,
        )
    };
    (read >= size).then_some(info)
}

#[cfg(not(target_os = "macos"))]
pub fn threads() -> Option<usize> {
    std::fs::read_to_string("/proc/self/status")
        .ok()?
        .lines()
        .find_map(|line| line.strip_prefix("Threads:"))?
        .trim()
        .parse()
        .ok()
}

pub fn open_descriptors() -> Option<usize> {
    let listed = std::fs::read_dir("/dev/fd").ok()?.count();
    Some(listed.saturating_sub(1))
}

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
        let mut sum = 0u64;
        for i in 0..2_000_000u64 {
            sum = sum.wrapping_add(i * i);
        }
        assert!(sum > 0);
        let after = of_this_process();
        assert!(after.cpu >= before.cpu);
        assert!(after.peak_memory > 0);
    }

    #[test]
    fn the_threads_and_descriptors_held_are_counted() {
        let held: Vec<std::fs::File> = (0..64)
            .map(|_| std::fs::File::open("/dev/null").unwrap())
            .collect();
        let (stop, stopped) = std::sync::mpsc::channel::<()>();
        let parked = std::thread::spawn(move || stopped.recv());
        assert!(open_descriptors().unwrap() >= held.len());
        assert!(threads().unwrap() >= 2);
        drop(stop);
        let _ = parked.join();
    }

    const GROWTH: u64 = 8 * 1024 * 1024;

    const GROWTH_SEEN: u64 = GROWTH / 2;

    const MOST: u64 = 512 * 1024 * 1024;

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

    struct MappedPages {
        base: *mut libc::c_void,
        len: usize,
    }

    impl MappedPages {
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
