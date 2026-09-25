//! Keeping the assignment table on disk.

use std::fs::{self, File};
use std::io::{self, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use anyhow::Context;
use jiyu_core::table::{Record, Table};
use serde::{Deserialize, Serialize};

const SCHEMA_VERSION: u32 = 2;

#[derive(Serialize, Deserialize)]
struct AssignmentsFile {
    version: u32,
    records: Vec<Record>,
}

/// Version 1, where a server's place in its directory was the order it was
/// first seen in rather than its port.
///
/// Read so that the URLs a user already has keep working; each row moves to
/// its port the next time that server runs.
mod v1 {
    use std::path::PathBuf;

    use jiyu_core::table::{Entry, Key, Place, Record, Slot};
    use serde::Deserialize;

    #[derive(Deserialize)]
    pub(super) struct File {
        pub records: Vec<Row>,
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

impl Store {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    /// Loads the table. A missing file gives an empty table. A file that
    /// cannot be read as this schema is moved aside so it is not lost, and
    /// an empty table is used; losing kept names is better than not starting.
    pub fn load(&self) -> anyhow::Result<Table> {
        let bytes = match fs::read(&self.path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Table::new()),
            Err(err) => return Err(err).with_context(|| format!("reading {}", self.path.display())),
        };
        // An older schema is migrated rather than set aside: these rows are
        // the URLs the user has in open tabs and in their notes.
        if let Ok(file) = serde_json::from_slice::<serde_json::Value>(&bytes)
            && file.get("version").and_then(serde_json::Value::as_u64) == Some(1)
            && let Ok(old) = serde_json::from_value::<v1::File>(file)
        {
            let records: Vec<Record> = old.records.into_iter().map(Record::from).collect();
            tracing::info!(
                names = records.len(),
                "read the assignments written by an older jiyu"
            );
            return Ok(Table::from_records(records));
        }
        match serde_json::from_slice::<AssignmentsFile>(&bytes) {
            Ok(file) if file.version == SCHEMA_VERSION => Ok(Table::from_records(file.records)),
            outcome => {
                let aside = self.path.with_extension("json.unreadable");
                fs::rename(&self.path, &aside)?;
                let reason = match outcome {
                    Ok(file) => format!("unknown schema version {}", file.version),
                    Err(err) => err.to_string(),
                };
                tracing::warn!(moved_to = %aside.display(), %reason, "could not read the assignments; starting empty");
                Ok(Table::new())
            }
        }
    }

    /// Replaces the file with `records`.
    pub fn save(&self, records: Vec<Record>) -> io::Result<()> {
        let file = AssignmentsFile {
            version: SCHEMA_VERSION,
            records,
        };
        write_json(&self.path, &file)
    }
}

/// Replaces the file at `path` with `value` as JSON, so that a crash or a
/// power loss leaves either the old or the new contents, never a partial
/// file. The directory is made private to the owner.
pub fn write_json(path: &Path, value: &impl Serialize) -> io::Result<()> {
    let dir = path.parent().expect("a data file has a parent directory");
    fs::create_dir_all(dir)?;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;

    let bytes = serde_json::to_vec_pretty(value).map_err(io::Error::other)?;
    let tmp = path.with_extension("json.tmp");
    let mut out = File::create(&tmp)?;
    out.write_all(&bytes)?;
    out.sync_all()?;
    fs::rename(&tmp, path)?;
    File::open(dir)?.sync_all()
}

/// Reads JSON from `path`, or `T::default()` when the file is missing or
/// unreadable. For small records where starting over is harmless.
pub fn read_json_or_default<T: serde::de::DeserializeOwned + Default>(path: &Path) -> T {
    fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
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
    fn missing_file_gives_an_empty_table() {
        let dir = tempfile::tempdir().unwrap();
        assert!(store(&dir).load().unwrap().is_empty());
    }

    /// The names an older jiyu wrote are the URLs the user has in open tabs.
    /// They are read, not set aside.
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

    /// The processes a row records were added without a new schema version,
    /// because a row without them reads as a row whose server was last held
    /// by nothing — which is what it is (#135). Bumping the version would
    /// have thrown every name away the first time a user ran an older jiyu
    /// again, and since ADR 0019 the binary behind the daemon changes by
    /// itself.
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

    /// A row with no process to record is written exactly as it was before,
    /// so an older jiyu reads the file it always read.
    #[test]
    fn a_row_holding_no_process_is_written_as_it_always_was() {
        let dir = tempfile::tempdir().unwrap();
        store(&dir).save(table_with_one_name().records()).unwrap();
        let written = fs::read_to_string(dir.path().join("jiyu/assignments.json")).unwrap();
        assert!(!written.contains("processes"), "{written}");
        assert!(!written.contains("\"run\""), "{written}");
    }

    /// The command that started a server was added the same way the
    /// processes were, and for the same reason: a row without it reads as a
    /// row no `jiyu run` is known to have started, which is what it is
    /// (#148). The version is not bumped, so a user who runs an older jiyu
    /// again keeps every name.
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
    fn the_data_directory_is_private() {
        let dir = tempfile::tempdir().unwrap();
        store(&dir).save(Vec::new()).unwrap();
        let mode = fs::metadata(dir.path().join("jiyu"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o700);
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
}
