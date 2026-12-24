use std::fs;
use std::io;

use super::still_at;

#[test]
fn a_file_is_still_at_its_path_until_the_path_names_another_file_or_none() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("jiyu");
    fs::write(&path, b"first").unwrap();
    let opened = fs::File::open(&path).unwrap();
    assert!(still_at(&opened, &path).unwrap());

    let other = dir.path().join("other");
    fs::write(&other, b"second").unwrap();
    assert!(
        !still_at(&opened, &other).unwrap(),
        "another file on the same device"
    );

    fs::rename(&other, &path).unwrap();
    assert!(!still_at(&opened, &path).unwrap(), "replaced by another file");

    fs::remove_file(&path).unwrap();
    assert!(!still_at(&opened, &path).unwrap(), "removed");

    let missing_parent = dir.path().join("missing").join("child");
    assert!(!still_at(&opened, &missing_parent).unwrap(), "a missing parent");
    fs::write(dir.path().join("plain"), b"").unwrap();
    let err = still_at(&opened, &dir.path().join("plain").join("child")).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::NotADirectory);
}
