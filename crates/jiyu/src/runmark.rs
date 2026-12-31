use std::path::{Path, PathBuf};

use jiyu_core::table::Process;

#[derive(Clone, Debug)]
pub struct Marks {
    dir: PathBuf,
}

fn file_name(mark: Process) -> String {
    format!("{}-{}", mark.pid, mark.started_at)
}

fn parse(name: &str) -> Option<Process> {
    let (pid, started_at) = name.split_once('-')?;
    Some(Process {
        pid: pid.parse().ok()?,
        started_at: started_at.parse().ok()?,
    })
}

pub fn alive(process: Process) -> bool {
    jiyu_platform::listen::started_at(process.pid) == Some(process.started_at)
}

impl Marks {
    pub fn in_dir(dir: PathBuf) -> Self {
        Self { dir }
    }

    pub fn located() -> anyhow::Result<Self> {
        Ok(Self::in_dir(jiyu_platform::paths::data_dir()?.join("run-marks")))
    }

    pub fn mark_self(&self, command: &str) -> std::io::Result<()> {
        self.mark(std::process::id(), command)
    }

    pub fn mark(&self, pid: u32, command: &str) -> std::io::Result<()> {
        let Some(started_at) = jiyu_platform::listen::started_at(pid) else {
            return Ok(());
        };
        self.sweep();
        let mark = Process { pid, started_at };
        jiyu_platform::private::write(&self.dir.join(file_name(mark)), command.as_bytes())
    }

    pub fn matching(&self, pids: &[u32]) -> Option<Process> {
        let marks = self.read();
        pids.iter().find_map(|pid| {
            marks
                .iter()
                .copied()
                .find(|mark| mark.pid == *pid && alive(*mark))
        })
    }

    fn read(&self) -> Vec<Process> {
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        entries
            .flatten()
            .filter_map(|entry| parse(entry.file_name().to_str()?))
            .collect()
    }

    fn sweep(&self) {
        for mark in self.read() {
            if !alive(mark) {
                let _ = std::fs::remove_file(self.dir.join(file_name(mark)));
            }
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn of_this_process() -> Option<Process> {
        let pid = std::process::id();
        Some(Process {
            pid,
            started_at: jiyu_platform::listen::started_at(pid)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mark_names_the_process_and_the_moment_it_started() {
        let mark = Process {
            pid: 30938,
            started_at: 1_790_146_239_781_520,
        };
        assert_eq!(file_name(mark), "30938-1790146239781520");
        assert_eq!(parse(&file_name(mark)), Some(mark));
        assert_eq!(parse("30938"), None);
        assert_eq!(parse("run-marks"), None);
    }

    #[test]
    fn a_process_is_alive_only_while_its_own_start_time_answers() {
        let pid = std::process::id();
        let started_at = jiyu_platform::listen::started_at(pid).expect("this process runs");
        assert!(alive(Process { pid, started_at }));
        let before = Process {
            pid,
            started_at: started_at - 1,
        };
        assert!(!alive(before), "another process has the pid now");
    }

    #[test]
    fn this_process_is_marked_and_recognised_by_its_own_mark() {
        let tmp = tempfile::tempdir().unwrap();
        let marks = Marks::in_dir(tmp.path().join("run-marks"));
        assert!(
            marks.matching(&[std::process::id()]).is_none(),
            "nothing is marked yet"
        );
        marks.mark_self("ruby server.rb").unwrap();
        if jiyu_platform::listen::started_at(std::process::id()).is_none() {
            return;
        }
        assert_eq!(marks.matching(&[std::process::id()]), Marks::of_this_process());
        let mark = Process {
            pid: std::process::id(),
            started_at: jiyu_platform::listen::started_at(std::process::id()).unwrap(),
        };
        let mode = |path: &Path| {
            std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(path).unwrap().permissions()) & 0o777
        };
        assert_eq!(mode(&marks.dir().join(file_name(mark))), 0o600);
        assert_eq!(mode(marks.dir()), 0o700);
        assert!(
            marks.matching(&[1, std::process::id()]).is_some(),
            "an ancestor counts too"
        );
        assert!(marks.matching(&[1]).is_none());
        assert_eq!(
            marks.matching(&[1, std::process::id()]).map(|mark| mark.pid),
            Some(std::process::id())
        );
    }

    #[test]
    fn a_mark_left_for_a_process_that_ended_matches_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let marks = Marks::in_dir(tmp.path().join("run-marks"));
        let pid = std::process::id();
        let stale = Process { pid, started_at: 1 };
        std::fs::create_dir_all(marks.dir()).unwrap();
        std::fs::write(marks.dir().join(file_name(stale)), "ruby server.rb").unwrap();
        assert!(
            marks.matching(&[pid]).is_none(),
            "this process did not start in 1970, so the mark is not its own"
        );
        marks.sweep();
        assert!(!marks.dir().join(file_name(stale)).exists(), "swept away");
    }
}

#[cfg(test)]
mod properties {
    use proptest::prelude::*;

    use super::*;

    proptest! {
        #![proptest_config(ProptestConfig { cases: 256, ..ProptestConfig::default() })]

        #[test]
        fn a_mark_is_read_back_from_its_file_name(pid in any::<u32>(), started_at in any::<u64>()) {
            let mark = Process { pid, started_at };
            prop_assert_eq!(parse(&file_name(mark)), Some(mark));
        }

        #[test]
        fn any_file_name_read_as_a_mark_is_that_marks_own(name in "\\PC{0,30}|[0-9]{1,10}-[0-9]{1,20}") {
            if let Some(mark) = parse(&name) {
                prop_assert_eq!(parse(&file_name(mark)), Some(mark));
            }
        }
    }
}
