use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Usage {
    pub cpu: Duration,
    pub resident_memory: u64,
    pub peak_memory: u64,
}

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
    fn the_time_a_thread_spends_is_in_the_time_of_its_process() {
        use std::io::Read as _;

        let spent = || of_this_thread_cpu().unwrap();
        let mut zeroes = std::fs::File::open("/dev/zero").unwrap();
        let mut buf = vec![0; 1 << 20];
        let before = spent();
        while spent() < before + Duration::from_millis(100) {
            zeroes.read_exact(&mut buf).unwrap();
        }
        assert!(of_this_process().cpu + Duration::from_millis(20) >= spent());
    }

    #[test]
    fn a_time_the_os_gives_in_two_parts_is_read_whole() {
        let value = libc::timeval {
            tv_sec: 2,
            tv_usec: 500_000,
        };
        assert_eq!(time(value), Duration::from_millis(2_500));
    }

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
