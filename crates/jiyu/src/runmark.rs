use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub struct Marks {
    dir: PathBuf,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Mark {
    pid: u32,
    started_at: u64,
}

impl Mark {
    fn file_name(self) -> String {
        format!("{}-{}", self.pid, self.started_at)
    }

    fn parse(name: &str) -> Option<Self> {
        let (pid, started_at) = name.split_once('-')?;
        Some(Self {
            pid: pid.parse().ok()?,
            started_at: started_at.parse().ok()?,
        })
    }

    fn still_running(self) -> bool {
        jiyu_platform::listen::started_at(self.pid) == Some(self.started_at)
    }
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
        let mark = Mark { pid, started_at };
        jiyu_platform::private::write(&self.dir.join(mark.file_name()), command.as_bytes())
    }

    pub fn matching(&self, pids: &[u32]) -> Option<jiyu_core::table::Process> {
        let marks = self.read();
        pids.iter().find_map(|pid| {
            marks
                .iter()
                .find(|mark| mark.pid == *pid && mark.still_running())
                .map(|mark| jiyu_core::table::Process {
                    pid: mark.pid,
                    started_at: mark.started_at,
                })
        })
    }

    fn read(&self) -> Vec<Mark> {
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        entries
            .flatten()
            .filter_map(|entry| Mark::parse(entry.file_name().to_str()?))
            .collect()
    }

    fn sweep(&self) {
        for mark in self.read() {
            if !mark.still_running() {
                let _ = std::fs::remove_file(self.dir.join(mark.file_name()));
            }
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn of_this_process() -> Option<jiyu_core::table::Process> {
        let pid = std::process::id();
        Some(jiyu_core::table::Process {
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
        let mark = Mark {
            pid: 30938,
            started_at: 1_790_146_239_781_520,
        };
        assert_eq!(mark.file_name(), "30938-1790146239781520");
        assert_eq!(Mark::parse(&mark.file_name()), Some(mark));
        assert_eq!(Mark::parse("30938"), None);
        assert_eq!(Mark::parse("run-marks"), None);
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
        let mark = Mark {
            pid: std::process::id(),
            started_at: jiyu_platform::listen::started_at(std::process::id()).unwrap(),
        };
        let mode = |path: &Path| {
            std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(path).unwrap().permissions()) & 0o777
        };
        assert_eq!(mode(&marks.dir().join(mark.file_name())), 0o600);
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
        let stale = Mark { pid, started_at: 1 };
        std::fs::create_dir_all(marks.dir()).unwrap();
        std::fs::write(marks.dir().join(stale.file_name()), "ruby server.rb").unwrap();
        assert!(
            marks.matching(&[pid]).is_none(),
            "this process did not start in 1970, so the mark is not its own"
        );
        marks.sweep();
        assert!(!marks.dir().join(stale.file_name()).exists(), "swept away");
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
            let mark = Mark { pid, started_at };
            prop_assert_eq!(Mark::parse(&mark.file_name()), Some(mark));
        }

        #[test]
        fn any_file_name_read_as_a_mark_is_that_marks_own(name in "\\PC{0,30}|[0-9]{1,10}-[0-9]{1,20}") {
            if let Some(mark) = Mark::parse(&name) {
                prop_assert_eq!(Mark::parse(&mark.file_name()), Some(mark));
            }
        }
    }
}
