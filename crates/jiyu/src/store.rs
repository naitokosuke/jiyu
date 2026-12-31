use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use anyhow::Context;
use jiyu_core::table::{Record, Table};
use serde::{Deserialize, Serialize};

const SCHEMA_VERSION: u32 = 2;

#[derive(Serialize, Deserialize)]
struct AssignmentsFile<R = Record> {
    version: u32,
    records: Vec<R>,
}

mod v1 {
    use std::path::PathBuf;

    use jiyu_core::table::{Entry, Key, Place, Record, Slot};
    use serde::Deserialize;

    #[derive(Deserialize)]
    pub(super) struct File {
        pub records: Vec<serde_json::Value>,
    }

    #[derive(Deserialize)]
    pub(super) struct Row {
        key: OldKey,
        entry: Entry,
    }

    #[derive(Deserialize)]
    struct OldKey {
        worktree: Option<PathBuf>,
        branch: Option<String>,
        dir: PathBuf,
        ordinal: u32,
    }

    impl From<Row> for Record {
        fn from(row: Row) -> Self {
            Record {
                key: Key {
                    place: Place {
                        worktree: row.key.worktree,
                        branch: row.key.branch,
                        dir: row.key.dir,
                    },
                    slot: Slot::Nth(row.key.ordinal),
                },
                entry: row.entry,
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct Store {
    path: PathBuf,
}

fn move_aside(path: &Path) -> io::Result<PathBuf> {
    let first = path.with_extension("json.unreadable");
    for n in 0..1000 {
        let aside = if n == 0 {
            first.clone()
        } else {
            let mut name = first.clone().into_os_string();
            name.push(format!(".{n}"));
            PathBuf::from(name)
        };
        match fs::hard_link(path, &aside) {
            Ok(()) => {
                fs::remove_file(path)?;
                return Ok(aside);
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::Unsupported
                        | io::ErrorKind::CrossesDevices
                        | io::ErrorKind::PermissionDenied
                ) =>
            {
                if !aside.try_exists()? {
                    fs::rename(path, &aside)?;
                    return Ok(aside);
                }
            }
            Err(err) => return Err(err),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        format!("{} and the 999 names after it are all taken", first.display()),
    ))
}

impl Store {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    pub fn load(&self) -> anyhow::Result<Table> {
        let bytes = match fs::read(&self.path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Table::new()),
            Err(err) => return Err(err).with_context(|| format!("reading {}", self.path.display())),
        };
        if let Ok(file) = serde_json::from_slice::<serde_json::Value>(&bytes)
            && file.get("version").and_then(serde_json::Value::as_u64) == Some(1)
            && let Ok(old) = serde_json::from_value::<v1::File>(file)
        {
            let records: Vec<Record> = known_entries::<v1::Row>(&self.path, old.records)
                .map(Record::from)
                .collect();
            tracing::info!(
                names = records.len(),
                "read the assignments written by an older jiyu"
            );
            return Ok(Table::from_records(records));
        }
        match serde_json::from_slice::<AssignmentsFile<serde_json::Value>>(&bytes) {
            Ok(file) if file.version == SCHEMA_VERSION => {
                Ok(Table::from_records(known_entries(&self.path, file.records)))
            }
            outcome => {
                let aside = move_aside(&self.path)
                    .with_context(|| format!("moving the unreadable {} aside", self.path.display()))?;
                let reason = match outcome {
                    Ok(file) => format!("unknown schema version {}", file.version),
                    Err(err) => err.to_string(),
                };
                tracing::warn!(
                    file = %self.path.display(),
                    moved_to = %aside.display(),
                    %reason,
                    "could not read the assignments, so every dev server is named again; the old file is kept beside it"
                );
                Ok(Table::new())
            }
        }
    }

    pub fn save(&self, records: Vec<Record>) -> io::Result<()> {
        let file = AssignmentsFile {
            version: SCHEMA_VERSION,
            records,
        };
        write_json(&self.path, &file)
    }
}

pub fn write_json(path: &Path, value: &impl Serialize) -> io::Result<()> {
    replace_with_json(path, value)
        .map_err(|err| io::Error::new(err.kind(), format!("writing {}: {err}", path.display())))
}

fn replace_with_json(path: &Path, value: &impl Serialize) -> io::Result<()> {
    let bytes = serde_json::to_vec_pretty(value).map_err(io::Error::other)?;
    jiyu_platform::private::write(path, &bytes)
}

pub fn read_json_or_default<T: serde::de::DeserializeOwned + Default>(path: &Path) -> T {
    fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

pub fn known_entries<T: serde::de::DeserializeOwned>(
    path: &Path,
    entries: impl IntoIterator<Item = serde_json::Value>,
) -> impl Iterator<Item = T> {
    entries
        .into_iter()
        .filter_map(move |entry| match T::deserialize(&entry) {
            Ok(known) => Some(known),
            Err(error) => {
                tracing::warn!(path = %path.display(), %entry, %error, "skipped an entry this jiyu does not know");
                None
            }
        })
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use jiyu_core::name::Origin;
    use jiyu_core::table::{Key, Place};

    use super::*;

    fn store(dir: &tempfile::TempDir) -> Store {
        Store::new(dir.path().join("jiyu/assignments.json"))
    }

    fn table_with_one_name() -> Table {
        let mut table = Table::new();
        let key = Key {
            place: Place {
                worktree: None,
                branch: None,
                dir: PathBuf::from("/tmp/site"),
            },
            slot: jiyu_core::table::Slot::Port(0),
        };
        table
            .assign(key, &Origin::Plain { dir: "site".into() }.base_name(), None, 7)
            .unwrap();
        table
    }

    #[test]
    fn writers_at_once_each_publish_a_whole_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("jiyu/ports.json");
        std::thread::scope(|scope| {
            for writer in 0..8u32 {
                let path = &path;
                scope.spawn(move || {
                    let value: Vec<u32> = vec![writer; 20_000];
                    for _ in 0..20 {
                        write_json(path, &value).expect("every write lands");
                        let read: Vec<u32> = serde_json::from_slice(&std::fs::read(path).unwrap())
                            .expect("what is there is one whole write");
                        assert_eq!(read.len(), 20_000);
                    }
                });
            }
        });
        let left: Vec<_> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(left, ["ports.json"], "no temporary file is left behind");
    }

    #[test]
    fn missing_file_gives_an_empty_table() {
        let dir = tempfile::tempdir().unwrap();
        assert!(store(&dir).load().unwrap().is_empty());
    }

    #[test]
    fn names_written_by_an_older_jiyu_are_kept() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(&dir);
        std::fs::create_dir_all(store.path.parent().unwrap()).unwrap();
        std::fs::write(
            &store.path,
            r#"{"version":1,"records":[{"key":{"worktree":"/src/shop","branch":"main",
               "dir":"/src/shop","ordinal":0},"entry":{"base":["main","shop"],
               "name":["main","shop"],"running":true,"last_used":7}}]}"#,
        )
        .unwrap();

        let table = store.load().unwrap();
        let (key, entry) = table.iter().next().expect("the name survived");
        assert_eq!(entry.name.host("localhost"), "main.shop.localhost");
        assert_eq!(key.slot, jiyu_core::table::Slot::Nth(0));
        assert!(!store.path.with_extension("json.unreadable").exists());
    }

    #[test]
    fn names_written_before_processes_were_recorded_still_read() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(&dir);
        std::fs::create_dir_all(store.path.parent().unwrap()).unwrap();
        std::fs::write(
            &store.path,
            r#"{"version":2,"records":[{"key":{"worktree":"/src/shop","branch":"main",
               "dir":"/src/shop","slot":{"port":8932}},"entry":{"base":["main","shop"],
               "name":["main","shop"],"running":true,"last_used":7}}]}"#,
        )
        .unwrap();

        let table = store.load().unwrap();
        let (_, entry) = table.iter().next().expect("the name survived");
        assert_eq!(entry.name.host("localhost"), "main.shop.localhost");
        assert!(entry.processes.is_empty());
        assert!(!store.path.with_extension("json.unreadable").exists());
    }

    #[test]
    fn a_row_holding_no_process_is_written_as_it_always_was() {
        let dir = tempfile::tempdir().unwrap();
        store(&dir).save(table_with_one_name().records()).unwrap();
        let written = fs::read_to_string(dir.path().join("jiyu/assignments.json")).unwrap();
        assert!(!written.contains("processes"), "{written}");
        assert!(!written.contains("\"run\""), "{written}");
    }

    #[test]
    fn the_command_a_run_was_given_survives_the_file_and_is_read_by_an_older_jiyu() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(&dir);
        let mut table = table_with_one_name();
        let key = table.iter().next().map(|(key, _)| key.clone()).unwrap();
        table.remember_run(&key, "pnpm dev".to_owned());
        store.save(table.records()).unwrap();

        let written = fs::read_to_string(dir.path().join("jiyu/assignments.json")).unwrap();
        assert!(written.contains("\"version\": 2"), "{written}");
        assert!(written.contains("pnpm dev"), "{written}");
        let read_back = store.load().unwrap();
        let (_, entry) = read_back.iter().next().expect("the row survived");
        assert_eq!(entry.run.as_deref(), Some("pnpm dev"));
    }

    #[test]
    fn saved_records_load_back() {
        let dir = tempfile::tempdir().unwrap();
        let table = table_with_one_name();
        store(&dir).save(table.records()).unwrap();
        assert_eq!(store(&dir).load().unwrap().records(), table.records());
        assert!(!dir.path().join("jiyu/assignments.json.tmp").exists());
    }

    #[test]
    fn the_data_directory_and_the_table_are_private() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        store(&dir).save(Vec::new()).unwrap();
        let mode = |path: PathBuf| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(dir.path().join("jiyu")), 0o700);
        assert_eq!(mode(dir.path().join("jiyu/assignments.json")), 0o600);
    }

    #[test]
    fn a_record_that_cannot_be_written_leaves_the_previous_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("jiyu/ports.json");
        write_json(&path, &vec![1u32]).unwrap();
        let unwritable: std::collections::HashMap<(u8, u8), u8> = [((1, 2), 3)].into();
        assert!(write_json(&path, &unwritable).is_err());
        let kept: Vec<u32> = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(kept, [1]);
    }

    #[test]
    fn a_file_that_cannot_be_written_is_named() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("jiyu"), "").unwrap();
        let err = store(&dir).save(Vec::new()).unwrap_err();
        let said = err.to_string();
        assert!(said.starts_with("writing "), "{said}");
        assert!(said.contains("jiyu/assignments.json"), "{said}");
    }

    #[test]
    fn a_row_with_a_name_that_is_not_a_label_is_dropped_and_the_others_kept() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(&dir);
        fs::create_dir_all(store.path.parent().unwrap()).unwrap();
        fs::write(
            &store.path,
            r#"{"version":2,"records":[
               {"key":{"worktree":"/src/shop","branch":"main","dir":"/src/shop","slot":{"port":8932}},
                "entry":{"base":["main","shop"],"name":[],"running":false,"last_used":7}},
               {"key":{"worktree":"/src/cart","branch":"fix","dir":"/src/cart","slot":{"port":8933}},
                "entry":{"base":["fix","cart"],"name":["fix--cart","shop"],"running":false,"last_used":8}},
               {"key":{"worktree":"/src/blog","branch":"main","dir":"/src/blog","slot":{"port":8934}},
                "entry":{"base":["main","blog"],"name":["main","blog"],"running":false,"last_used":9}}]}"#,
        )
        .unwrap();

        let table = store.load().unwrap();
        let hosts: Vec<_> = table
            .iter()
            .map(|(_, entry)| entry.name.host("localhost"))
            .collect();
        assert_eq!(hosts, ["main.blog.localhost"]);
        assert!(!store.path.with_extension("json.unreadable").exists());
    }

    #[test]
    fn a_row_an_older_jiyu_wrote_with_a_name_that_is_not_a_label_is_dropped_alone() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(&dir);
        fs::create_dir_all(store.path.parent().unwrap()).unwrap();
        fs::write(
            &store.path,
            r#"{"version":1,"records":[
               {"key":{"worktree":"/src/shop","branch":"main","dir":"/src/shop","ordinal":0},
                "entry":{"base":["main","shop"],"name":["Main","shop"],"running":false,"last_used":7}},
               {"key":{"worktree":"/src/blog","branch":"main","dir":"/src/blog","ordinal":0},
                "entry":{"base":["main","blog"],"name":["main","blog"],"running":false,"last_used":9}}]}"#,
        )
        .unwrap();

        let table = store.load().unwrap();
        let hosts: Vec<_> = table
            .iter()
            .map(|(_, entry)| entry.name.host("localhost"))
            .collect();
        assert_eq!(hosts, ["main.blog.localhost"]);
        assert!(!store.path.with_extension("json.unreadable").exists());
    }

    #[test]
    fn a_file_repeating_a_name_reads_back_as_one_row() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(&dir);
        fs::create_dir_all(store.path.parent().unwrap()).unwrap();
        fs::write(
            &store.path,
            r#"{"version":2,"records":[
               {"key":{"worktree":"/src/shop","branch":"main","dir":"/src/shop","slot":{"port":8932}},
                "entry":{"base":["main","shop"],"name":["main","shop"],"running":false,"last_used":7}},
               {"key":{"worktree":"/work/shop","branch":"main","dir":"/work/shop","slot":{"port":8932}},
                "entry":{"base":["main","shop"],"name":["main","shop"],"running":false,"last_used":9}}]}"#,
        )
        .unwrap();

        let table = store.load().unwrap();
        assert!(table.invariant());
        let dirs: Vec<_> = table.iter().map(|(key, _)| key.place.dir.clone()).collect();
        assert_eq!(dirs, [std::path::PathBuf::from("/work/shop")]);
    }

    #[test]
    fn unreadable_file_is_moved_aside() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(&dir);
        fs::create_dir_all(dir.path().join("jiyu")).unwrap();
        fs::write(dir.path().join("jiyu/assignments.json"), b"{ not json").unwrap();

        assert!(store.load().unwrap().is_empty());
        let aside = dir.path().join("jiyu/assignments.json.unreadable");
        assert_eq!(fs::read(aside).unwrap(), b"{ not json");
    }

    #[test]
    fn assignments_a_newer_jiyu_wrote_are_kept_aside_rather_than_read() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(&dir);
        store.save(table_with_one_name().records()).unwrap();
        let path = dir.path().join("jiyu/assignments.json");
        let mut newer: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        newer["version"] = (SCHEMA_VERSION + 1).into();
        let newer = newer.to_string();
        fs::write(&path, &newer).unwrap();

        assert!(store.load().unwrap().is_empty());
        let aside = dir.path().join("jiyu/assignments.json.unreadable");
        assert_eq!(fs::read_to_string(aside).unwrap(), newer);
    }

    #[test]
    fn assignments_that_cannot_be_read_are_an_error_and_not_an_empty_table() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(&dir);
        let path = dir.path().join("jiyu/assignments.json");
        fs::create_dir_all(&path).unwrap();
        let err = store.load().unwrap_err().to_string();
        assert!(err.contains(&path.display().to_string()), "{err}");
    }

    #[test]
    fn moving_aside_what_is_not_there_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let err = move_aside(&dir.path().join("assignments.json")).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn a_second_unreadable_file_does_not_replace_the_one_kept_aside() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(&dir);
        fs::create_dir_all(dir.path().join("jiyu")).unwrap();
        fs::write(dir.path().join("jiyu/assignments.json"), b"{ first").unwrap();
        assert!(store.load().unwrap().is_empty());
        fs::write(dir.path().join("jiyu/assignments.json"), b"{ second").unwrap();
        assert!(store.load().unwrap().is_empty());
        fs::write(dir.path().join("jiyu/assignments.json"), b"{ third").unwrap();
        assert!(store.load().unwrap().is_empty());

        assert!(!dir.path().join("jiyu/assignments.json").exists());
        assert_eq!(
            fs::read(dir.path().join("jiyu/assignments.json.unreadable")).unwrap(),
            b"{ first"
        );
        assert_eq!(
            fs::read(dir.path().join("jiyu/assignments.json.unreadable.1")).unwrap(),
            b"{ second"
        );
        assert_eq!(
            fs::read(dir.path().join("jiyu/assignments.json.unreadable.2")).unwrap(),
            b"{ third"
        );
    }
}
