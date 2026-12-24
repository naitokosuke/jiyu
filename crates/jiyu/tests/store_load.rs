use std::path::PathBuf;

use jiyu::store::Store;
use jiyu_core::name::Origin;
use jiyu_core::table::{Key, Place, Slot, Table};

fn one_name() -> Table {
    let mut table = Table::new();
    let key = Key {
        place: Place {
            worktree: None,
            branch: None,
            dir: PathBuf::from("/tmp/site"),
        },
        slot: Slot::Port(0),
    };
    table
        .assign(key, &Origin::Plain { dir: "site".into() }.base_name(), None, 7)
        .unwrap();
    table
}

#[test]
fn a_file_of_a_schema_this_build_does_not_know_is_set_aside_not_read() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("assignments.json");
    let store = Store::new(path.clone());
    store.save(one_name().records()).unwrap();
    assert_eq!(store.load().unwrap().records().len(), 1);

    let mut file: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    file["version"] = serde_json::json!(99);
    std::fs::write(&path, serde_json::to_vec(&file).unwrap()).unwrap();

    assert!(store.load().unwrap().records().is_empty());
    assert!(path.with_extension("json.unreadable").exists());
}

#[test]
fn a_file_that_cannot_be_read_is_an_error_but_a_missing_one_is_an_empty_table() {
    let dir = tempfile::tempdir().unwrap();
    assert!(
        Store::new(dir.path().join("missing.json"))
            .load()
            .unwrap()
            .records()
            .is_empty()
    );
    assert!(
        Store::new(dir.path().to_path_buf()).load().is_err(),
        "a directory where the file belongs"
    );
}
