use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

#[derive(Debug, thiserror::Error)]
pub enum PathError {
    #[error("the home directory could not be determined")]
    NoHome,
    #[error("the control socket path {path} is {len} bytes, over the limit of {limit} bytes")]
    SocketPathTooLong { path: PathBuf, len: usize, limit: usize },
}

/// Longest path `sun_path` can hold, excluding the trailing NUL.
#[cfg(target_os = "macos")]
const SOCKET_PATH_LIMIT: usize = 103;
#[cfg(not(target_os = "macos"))]
const SOCKET_PATH_LIMIT: usize = 107;

const SOCKET_FILE: &str = "jiyu.sock";

/// Location of the control socket.
///
/// On macOS the path is fixed under the home directory and ignores `XDG_*`
/// variables, because a LaunchAgent does not inherit the user's shell
/// environment and the CLI and the daemon must agree on it.
pub fn control_socket() -> Result<PathBuf, PathError> {
    let home = std::env::home_dir().ok_or(PathError::NoHome)?;
    let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR");
    let path = control_socket_in(&home, runtime_dir.as_deref());
    check_socket_path(&path)?;
    Ok(path)
}

fn control_socket_in(home: &Path, runtime_dir: Option<&OsStr>) -> PathBuf {
    let base = match runtime_dir {
        Some(dir) if cfg!(target_os = "linux") && !dir.is_empty() => PathBuf::from(dir).join("jiyu"),
        _ => home.join(".local/state/jiyu"),
    };
    base.join("run").join(SOCKET_FILE)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn socket_lives_in_a_dedicated_run_directory() {
        let path = control_socket_in(Path::new("/Users/a"), None);
        assert_eq!(path, Path::new("/Users/a/.local/state/jiyu/run/jiyu.sock"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_prefers_the_runtime_directory() {
        let path = control_socket_in(Path::new("/home/a"), Some(OsStr::new("/run/user/1000")));
        assert_eq!(path, Path::new("/run/user/1000/jiyu/run/jiyu.sock"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_ignores_the_runtime_directory() {
        let path = control_socket_in(Path::new("/Users/a"), Some(OsStr::new("/tmp/x")));
        assert_eq!(path, Path::new("/Users/a/.local/state/jiyu/run/jiyu.sock"));
    }

    #[test]
    fn rejects_paths_over_the_limit() {
        let long = PathBuf::from(format!("/{}", "a".repeat(SOCKET_PATH_LIMIT)));
        assert!(check_socket_path(&long).is_err());
        let fits = PathBuf::from(format!("/{}", "a".repeat(SOCKET_PATH_LIMIT - 1)));
        assert!(check_socket_path(&fits).is_ok());
    }
}
