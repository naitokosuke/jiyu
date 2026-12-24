use std::path::Path;

use jiyu_platform::paths;

fn named_jiyu(dir: &Path) {
    assert!(dir.is_absolute(), "{}", dir.display());
    assert_eq!(
        dir.file_name().and_then(|name| name.to_str()),
        Some("jiyu"),
        "{}",
        dir.display()
    );
}

#[test]
fn each_directory_is_an_absolute_path_named_after_jiyu() {
    named_jiyu(&paths::data_dir().unwrap());
    named_jiyu(&paths::state_dir().unwrap());
    named_jiyu(&paths::config_dir().unwrap());
}

#[test]
fn the_control_socket_is_an_absolute_path_inside_a_run_directory() {
    let socket = paths::control_socket().unwrap();
    assert!(socket.is_absolute(), "{}", socket.display());
    assert_eq!(
        socket
            .parent()
            .and_then(Path::file_name)
            .and_then(|name| name.to_str()),
        Some("run"),
        "{}",
        socket.display()
    );
}
