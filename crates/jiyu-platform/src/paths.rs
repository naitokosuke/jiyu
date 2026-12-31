use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

#[derive(Debug, thiserror::Error)]
pub enum PathError {
    #[error("the home directory could not be determined; set HOME to it")]
    NoHome,
    #[error(
        "the control socket path {path} is {len} bytes, over the limit of {limit} bytes for a Unix \
         socket; jiyu keeps it under the home directory, so it needs a home directory with a shorter path"
    )]
    SocketPathTooLong { path: PathBuf, len: usize, limit: usize },
}

#[cfg(target_os = "macos")]
const SOCKET_PATH_LIMIT: usize = 103;
#[cfg(not(target_os = "macos"))]
const SOCKET_PATH_LIMIT: usize = 107;

const SOCKET_FILE: &str = "jiyu.sock";

pub fn control_socket() -> Result<PathBuf, PathError> {
    let home = std::env::home_dir().ok_or(PathError::NoHome)?;
    let path = control_socket_in(&home);
    check_socket_path(&path)?;
    Ok(path)
}

fn control_socket_in(home: &Path) -> PathBuf {
    home.join(".local/state/jiyu/run").join(SOCKET_FILE)
}

pub fn data_dir() -> Result<PathBuf, PathError> {
    let home = std::env::home_dir().ok_or(PathError::NoHome)?;
    let data_home = std::env::var_os("XDG_DATA_HOME");
    Ok(data_dir_in(&home, data_home.as_deref()))
}

fn data_dir_in(home: &Path, data_home: Option<&OsStr>) -> PathBuf {
    xdg_dir(home, data_home, ".local/share")
}

pub fn state_dir() -> Result<PathBuf, PathError> {
    let home = std::env::home_dir().ok_or(PathError::NoHome)?;
    let state_home = std::env::var_os("XDG_STATE_HOME");
    Ok(xdg_dir(&home, state_home.as_deref(), ".local/state"))
}

pub fn config_dir() -> Result<PathBuf, PathError> {
    let home = std::env::home_dir().ok_or(PathError::NoHome)?;
    let config_home = std::env::var_os("XDG_CONFIG_HOME");
    Ok(xdg_dir(&home, config_home.as_deref(), ".config"))
}

fn xdg_dir(home: &Path, variable: Option<&OsStr>, default: &str) -> PathBuf {
    match variable.map(Path::new) {
        Some(dir) if dir.is_absolute() => dir.join("jiyu"),
        _ => home.join(default).join("jiyu"),
    }
}

pub fn check_socket_path(path: &Path) -> Result<(), PathError> {
    let len = path.as_os_str().as_bytes().len();
    if len > SOCKET_PATH_LIMIT {
        return Err(PathError::SocketPathTooLong {
            path: path.to_owned(),
            len,
            limit: SOCKET_PATH_LIMIT,
        });
    }
    Ok(())
}

pub fn environment() -> Vec<(String, String)> {
    directories(|key| std::env::var(key).ok())
}

fn directories(value: impl Fn(&str) -> Option<String>) -> Vec<(String, String)> {
    ["XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_STATE_HOME"]
        .into_iter()
        .filter_map(|key| {
            value(key)
                .filter(|v| v.starts_with('/'))
                .map(|v| (key.to_owned(), v))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_service_is_given_the_directories_set_to_an_absolute_path() {
        let set = |key: &str| match key {
            "XDG_CONFIG_HOME" => Some("/home/me/config".to_owned()),
            "XDG_DATA_HOME" => Some("relative/data".to_owned()),
            _ => None,
        };
        assert_eq!(
            directories(set),
            [("XDG_CONFIG_HOME".to_owned(), "/home/me/config".to_owned())]
        );
    }

    #[test]
    fn socket_lives_in_a_dedicated_run_directory() {
        let path = control_socket_in(Path::new("/Users/a"));
        assert_eq!(path, Path::new("/Users/a/.local/state/jiyu/run/jiyu.sock"));
    }

    #[test]
    fn data_dir_follows_xdg_data_home_when_absolute() {
        let home = Path::new("/Users/a");
        assert_eq!(data_dir_in(home, None), Path::new("/Users/a/.local/share/jiyu"));
        assert_eq!(
            data_dir_in(home, Some(OsStr::new("/data"))),
            Path::new("/data/jiyu")
        );
        assert_eq!(
            data_dir_in(home, Some(OsStr::new("relative"))),
            Path::new("/Users/a/.local/share/jiyu")
        );
    }

    #[test]
    fn rejects_paths_over_the_limit() {
        let long = PathBuf::from(format!("/{}", "a".repeat(SOCKET_PATH_LIMIT)));
        let said = check_socket_path(&long).unwrap_err().to_string();
        assert!(
            said.contains(&format!("over the limit of {SOCKET_PATH_LIMIT} bytes")),
            "{said}"
        );
        assert!(said.contains("home directory"), "{said}");
        let fits = PathBuf::from(format!("/{}", "a".repeat(SOCKET_PATH_LIMIT - 1)));
        assert!(check_socket_path(&fits).is_ok());
    }
}
