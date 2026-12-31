use std::ffi::CString;
use std::fmt::Write as _;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};

pub const UNIT: &str = "jiyu.service";

pub const MARK: &str = "JIYU_SERVICE";

const CAPABILITY: &str = "cap_net_bind_service=+ep";

const PRIVATE: u32 = 0o700;

const SUDO: [&str; 2] = ["/usr/bin/sudo", "/run/wrappers/bin/sudo"];

const SETCAP: [&str; 4] = [
    "/usr/sbin/setcap",
    "/sbin/setcap",
    "/usr/bin/setcap",
    "/run/current-system/sw/bin/setcap",
];

const VFS_CAP_REVISION_MASK: u32 = 0xFF00_0000;
const VFS_CAP_FLAGS_EFFECTIVE: u32 = 0x0000_0001;
const CAP_NET_BIND_SERVICE: u32 = 10;

pub fn unit_path(home: &Path) -> PathBuf {
    home.join(".config/systemd/user").join(UNIT)
}

pub fn binary_path(data_dir: &Path) -> PathBuf {
    data_dir.join("bin").join("jiyu")
}

#[derive(Clone, Debug)]
pub struct Unit {
    pub program: PathBuf,
    pub log: PathBuf,
    pub environment: Vec<(String, String)>,
}

impl Unit {
    pub fn text(&self) -> String {
        let mut out =
            String::from("[Unit]\nDescription=jiyu, stable HTTPS URLs for dev servers\n\n[Service]\n");
        let _ = writeln!(
            out,
            "ExecStart={} daemon run",
            quote(&self.program.to_string_lossy())
        );
        let mark = (MARK.to_owned(), crate::service::LABEL.to_owned());
        for (key, value) in std::iter::once(&mark).chain(&self.environment) {
            let _ = writeln!(out, "Environment={}", quote(&format!("{key}={value}")));
        }
        out.push_str("Restart=on-failure\nRestartSec=10\n");
        let log = specifiers(&self.log.to_string_lossy());
        let _ = writeln!(out, "StandardOutput=append:{log}\nStandardError=append:{log}");
        out.push_str("\n[Install]\nWantedBy=default.target\n");
        out
    }
}

fn specifiers(text: &str) -> String {
    text.replace('%', "%%")
}

fn quote(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\\' => escaped.push_str("\\\\"),
            '"' => escaped.push_str("\\\""),
            c if c.is_ascii_control() => {
                let _ = write!(escaped, "\\x{:02x}", u32::from(c));
            }
            c => escaped.push(c),
        }
    }
    format!("\"{}\"", specifiers(&escaped))
}

pub fn start() -> io::Result<Result<(), String>> {
    if let Err(err) = systemctl(&["daemon-reload"])? {
        return Ok(Err(err));
    }
    systemctl(&["enable", "--now", UNIT])
}

pub fn stop() -> io::Result<Result<(), String>> {
    systemctl(&["stop", UNIT])
}

pub fn disable() -> io::Result<Result<(), String>> {
    systemctl(&["disable", "--now", UNIT])
}

pub fn forget() -> io::Result<Result<(), String>> {
    systemctl(&["daemon-reload"])
}

pub fn is_active() -> bool {
    Command::new("systemctl")
        .args(["--user", "show", "--property=ActiveState", "--value", UNIT])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .is_ok_and(|out| {
            out.status.success() && holds_the_daemon(String::from_utf8_lossy(&out.stdout).trim())
        })
}

fn holds_the_daemon(active_state: &str) -> bool {
    matches!(
        active_state,
        "active" | "activating" | "reloading" | "refreshing" | "deactivating"
    )
}

fn systemctl(args: &[&str]) -> io::Result<Result<(), String>> {
    let output = Command::new("systemctl")
        .arg("--user")
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|err| io::Error::new(err.kind(), format!("running systemctl --user: {err}")))?;
    Ok(if output.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).trim().to_owned())
    })
}

pub fn install_binary(source: &Path, copy: &Path) -> io::Result<bool> {
    if same_contents(source, copy)? && is_private(copy)? {
        return Ok(false);
    }
    let dir = copy
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "the copy has no directory"))?;
    crate::private::create_dir(dir)?;
    let staging = copy.with_extension("new");
    fs::copy(source, &staging)?;
    fs::set_permissions(&staging, fs::Permissions::from_mode(PRIVATE))?;
    fs::rename(&staging, copy)?;
    Ok(true)
}

pub fn is_copy_of(copy: &Path, source: &Path) -> io::Result<bool> {
    same_contents(source, copy)
}

fn same_contents(source: &Path, copy: &Path) -> io::Result<bool> {
    let copy_len = match fs::metadata(copy) {
        Ok(meta) => meta.len(),
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(err),
    };
    if fs::metadata(source)?.len() != copy_len {
        return Ok(false);
    }
    Ok(fs::read(source)? == fs::read(copy)?)
}

fn is_private(copy: &Path) -> io::Result<bool> {
    let meta = fs::symlink_metadata(copy)?;
    Ok(meta.file_type().is_file() && meta.mode() & 0o7777 == PRIVATE)
}

pub fn remove_binary(copy: &Path) -> io::Result<bool> {
    match fs::remove_file(copy) {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err),
    }
}

#[expect(
    clippy::undocumented_unsafe_blocks,
    reason = "getxattr writes at most the length of the buffer it is given, and both strings are NUL-terminated"
)]
pub fn binds_low_ports(path: &Path) -> io::Result<bool> {
    let path = CString::new(path.as_os_str().as_bytes())?;
    let name = c"security.capability";
    let mut buf = [0u8; 64];
    let read = unsafe { libc::getxattr(path.as_ptr(), name.as_ptr(), buf.as_mut_ptr().cast(), buf.len()) };
    let Ok(read) = usize::try_from(read) else {
        let err = io::Error::last_os_error();
        return match err.raw_os_error() {
            Some(libc::ENODATA | libc::ENOTSUP) => Ok(false),
            _ => Err(err),
        };
    };
    Ok(grants_low_ports(buf.get(..read).unwrap_or_default()))
}

fn grants_low_ports(xattr: &[u8]) -> bool {
    let word = |at: usize| {
        xattr
            .get(at..at + 4)
            .and_then(|bytes| bytes.try_into().ok())
            .map(u32::from_le_bytes)
    };
    let Some(magic) = word(0) else {
        return false;
    };
    let needed = match magic & VFS_CAP_REVISION_MASK {
        0x0100_0000 => 12,
        0x0200_0000 => 20,
        0x0300_0000 => 24,
        _ => return false,
    };
    if xattr.len() < needed || magic & VFS_CAP_FLAGS_EFFECTIVE == 0 {
        return false;
    }
    word(4).is_some_and(|permitted| permitted & (1 << CAP_NET_BIND_SERVICE) != 0)
}

fn open_copy(copy: &Path) -> io::Result<fs::File> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(copy)?;
    let meta = file.metadata()?;
    let refuse = |why: &str| Err(io::Error::new(io::ErrorKind::InvalidInput, why.to_owned()));
    if !meta.file_type().is_file() {
        return refuse("it is not a regular file");
    }
    if meta.uid() != crate::current_uid() {
        return refuse("it is not owned by you");
    }
    if meta.mode() & 0o7777 != PRIVATE {
        return refuse("its mode is not 0700");
    }
    Ok(file)
}

#[cfg(test)]
mod still;

fn still_at(file: &fs::File, path: &Path) -> io::Result<bool> {
    let opened = file.metadata()?;
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(meta.dev() == opened.dev() && meta.ino() == opened.ino()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err),
    }
}

fn first_present<'a>(candidates: &[&'a str]) -> Option<&'a str> {
    candidates.iter().copied().find(|path| Path::new(path).is_file())
}

fn setcap(sudo: &str, setcap: &str, real: &Path) -> Command {
    let mut command = Command::new(sudo);
    command
        .arg(setcap)
        .arg(CAPABILITY)
        .arg(real)
        .stdin(Stdio::inherit());
    command
}

pub fn grant_low_ports(copy: &Path) -> io::Result<Result<(), String>> {
    grant(
        copy,
        first_present(&SUDO),
        first_present(&SETCAP),
        |sudo, program, real| {
            setcap(sudo, program, real)
                .status()
                .map_err(|err| io::Error::new(err.kind(), format!("running sudo setcap: {err}")))
        },
    )
}

fn grant(
    copy: &Path,
    sudo: Option<&str>,
    setcap: Option<&str>,
    run: impl FnOnce(&str, &str, &Path) -> io::Result<ExitStatus>,
) -> io::Result<Result<(), String>> {
    let file = match open_copy(copy) {
        Ok(file) => file,
        Err(err) => return Ok(Err(format!("refusing to grant {}: {err}", copy.display()))),
    };
    let real = fs::canonicalize(copy)?;
    if !still_at(&file, &real)? {
        return Ok(Err(format!(
            "refusing to grant {}: it was replaced while it was checked",
            copy.display()
        )));
    }
    let Some(sudo) = sudo else {
        return Ok(Err(format!(
            "no sudo at {}; run `setcap {CAPABILITY} {}` as root, then `jiyu init` again",
            SUDO.join(" or "),
            real.display()
        )));
    };
    let Some(setcap) = setcap else {
        return Ok(Err(format!(
            "no setcap at {}; install libcap, or run `setcap {CAPABILITY} {}` as root, then `jiyu init` again",
            SETCAP.join(" or "),
            real.display()
        )));
    };
    let status = run(sudo, setcap, &real)?;
    if !still_at(&file, &real)? {
        return Ok(Err(format!(
            "{shown} was replaced while sudo ran, so the capability may be on another file; check it with `getcap {shown}`",
            shown = real.display()
        )));
    }
    Ok(if status.success() {
        Ok(())
    } else {
        Err(format!(
            "`sudo setcap {CAPABILITY} {}` did not succeed ({status})",
            real.display()
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_unit_waiting_out_restart_sec_still_holds_the_daemon() {
        assert!(holds_the_daemon("active"));
        assert!(
            holds_the_daemon("activating"),
            "activating (auto-restart): systemd starts it again after RestartSec"
        );
        assert!(holds_the_daemon("reloading"));
        assert!(holds_the_daemon("deactivating"));
        assert!(!holds_the_daemon("inactive"));
        assert!(!holds_the_daemon("failed"));
        assert!(!holds_the_daemon(""));
    }

    fn unit() -> Unit {
        Unit {
            program: PathBuf::from("/home/a/.local/share/jiyu/bin/jiyu"),
            log: PathBuf::from("/home/a/.local/state/jiyu/daemon.log"),
            environment: vec![("XDG_DATA_HOME".into(), "/home/a/data".into())],
        }
    }

    fn xattr(magic: u32, permitted: u32, len: usize) -> Vec<u8> {
        let mut bytes = magic.to_le_bytes().to_vec();
        bytes.extend_from_slice(&permitted.to_le_bytes());
        bytes.resize(len, 0);
        bytes
    }

    #[test]
    fn the_unit_runs_the_copy_at_login_and_after_a_crash() {
        let text = unit().text();
        assert!(text.contains("ExecStart=\"/home/a/.local/share/jiyu/bin/jiyu\" daemon run\n"));
        assert!(text.contains("Restart=on-failure\n"));
        assert!(text.contains("WantedBy=default.target\n"));
        assert!(text.contains("StandardOutput=append:/home/a/.local/state/jiyu/daemon.log\n"));
        assert!(text.contains("Environment=\"XDG_DATA_HOME=/home/a/data\"\n"));
        assert!(text.contains(&format!("Environment=\"{MARK}={}\"\n", crate::service::LABEL)));
    }

    #[test]
    fn a_path_with_quotes_and_percent_signs_stays_one_argument() {
        let text = Unit {
            program: PathBuf::from("/home/a b/100%/\"x\"/jiyu"),
            ..unit()
        }
        .text();
        assert!(
            text.contains("ExecStart=\"/home/a b/100%%/\\\"x\\\"/jiyu\" daemon run\n"),
            "{text}"
        );
    }

    #[test]
    fn a_dollar_sign_in_the_program_path_is_written_as_it_is() {
        let text = Unit {
            program: PathBuf::from("/home/a/$work/jiyu"),
            ..unit()
        }
        .text();
        assert!(
            text.contains("ExecStart=\"/home/a/$work/jiyu\" daemon run\n"),
            "{text}"
        );
    }

    #[test]
    fn a_control_character_in_a_value_stays_on_its_own_line() {
        let text = Unit {
            program: PathBuf::from("/home/a/bin\n/jiyu"),
            environment: vec![(
                "XDG_DATA_HOME".into(),
                "/home/a/data\nExecStartPre=/bin/false\t".into(),
            )],
            ..unit()
        }
        .text();
        assert!(
            text.contains("ExecStart=\"/home/a/bin\\x0a/jiyu\" daemon run\n"),
            "{text}"
        );
        assert!(
            text.contains("Environment=\"XDG_DATA_HOME=/home/a/data\\x0aExecStartPre=/bin/false\\x09\"\n"),
            "{text}"
        );
        assert!(
            !text.lines().any(|line| line.starts_with("ExecStartPre")),
            "{text}"
        );
    }

    #[test]
    fn only_an_effective_bind_capability_counts() {
        let bind = 1 << CAP_NET_BIND_SERVICE;
        assert!(grants_low_ports(&xattr(0x0200_0001, bind, 20)));
        assert!(grants_low_ports(&xattr(0x0300_0001, bind, 24)));
        assert!(grants_low_ports(&xattr(0x0100_0001, bind, 12)));
        assert!(!grants_low_ports(&xattr(0x0200_0000, bind, 20)), "not effective");
        assert!(
            !grants_low_ports(&xattr(0x0200_0001, 1 << 12, 20)),
            "another capability"
        );
        assert!(!grants_low_ports(&xattr(0x0200_0001, bind, 12)), "cut short");
        assert!(
            !grants_low_ports(&xattr(0x0900_0001, bind, 24)),
            "unknown revision"
        );
        assert!(!grants_low_ports(&[]));
    }

    #[test]
    fn a_plain_file_has_no_capability() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("jiyu");
        fs::write(&file, b"binary").unwrap();
        assert!(!binds_low_ports(&file).unwrap());
    }

    #[test]
    fn the_copy_is_written_once_and_left_alone_while_it_matches() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("jiyu");
        fs::write(&source, b"first").unwrap();
        let copy = binary_path(&dir.path().join("data"));

        assert!(install_binary(&source, &copy).unwrap());
        assert!(is_copy_of(&copy, &source).unwrap());
        assert_eq!(fs::metadata(&copy).unwrap().permissions().mode() & 0o777, 0o700);
        assert!(
            !install_binary(&source, &copy).unwrap(),
            "a matching copy keeps its capability"
        );

        fs::write(&source, b"second").unwrap();
        assert!(!is_copy_of(&copy, &source).unwrap());
        assert!(install_binary(&source, &copy).unwrap());
        assert_eq!(fs::read(&copy).unwrap(), b"second");

        assert!(remove_binary(&copy).unwrap());
        assert!(!remove_binary(&copy).unwrap());
    }

    #[test]
    fn a_matching_copy_that_others_can_run_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("jiyu");
        fs::write(&source, b"binary").unwrap();
        let copy = binary_path(&dir.path().join("data"));
        install_binary(&source, &copy).unwrap();
        fs::set_permissions(&copy, fs::Permissions::from_mode(0o755)).unwrap();

        assert!(install_binary(&source, &copy).unwrap());
        assert_eq!(fs::metadata(&copy).unwrap().permissions().mode() & 0o777, 0o700);
        assert!(open_copy(&copy).is_ok());
        assert!(!install_binary(&source, &copy).unwrap());
    }

    #[test]
    fn only_the_owners_private_copy_is_granted() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("jiyu");
        fs::write(&source, b"binary").unwrap();
        let copy = binary_path(&dir.path().join("data"));
        install_binary(&source, &copy).unwrap();
        assert!(open_copy(&copy).is_ok());

        fs::set_permissions(&copy, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(open_copy(&copy).is_err(), "others could run it");
        assert!(grant_low_ports(&copy).unwrap().is_err());
    }

    #[test]
    fn a_symlink_in_place_of_the_copy_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("python3");
        fs::write(&target, b"interpreter").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o700)).unwrap();
        let copy = binary_path(&dir.path().join("data"));
        fs::create_dir_all(copy.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&target, &copy).unwrap();

        assert!(open_copy(&copy).is_err());
        let refused = grant_low_ports(&copy).unwrap().unwrap_err();
        assert!(refused.contains("refusing"), "{refused}");
    }

    fn private_copy(dir: &Path) -> PathBuf {
        let source = dir.join("jiyu");
        fs::write(&source, b"binary").unwrap();
        let copy = binary_path(&dir.join("data"));
        install_binary(&source, &copy).unwrap();
        copy
    }

    fn exited(code: i32) -> ExitStatus {
        std::os::unix::process::ExitStatusExt::from_raw(code << 8)
    }

    #[test]
    fn setcap_is_handed_the_checked_copy_itself_and_not_a_link_to_it() {
        let dir = tempfile::tempdir().unwrap();
        let copy = private_copy(dir.path());
        let real = fs::canonicalize(&copy).unwrap();
        let mut handed = None;

        let granted = grant(
            &copy,
            Some("/usr/bin/sudo"),
            Some(SETCAP[0]),
            |sudo, program, path| {
                let args: Vec<_> = setcap(sudo, program, path)
                    .get_args()
                    .map(ToOwned::to_owned)
                    .collect();
                handed = Some((path.to_path_buf(), args));
                let meta = fs::symlink_metadata(path)?;
                Ok(exited(i32::from(!meta.file_type().is_file())))
            },
        );

        assert_eq!(
            granted.unwrap(),
            Ok(()),
            "setcap takes only a regular file, never a symlink"
        );
        let (path, args) = handed.unwrap();
        assert_eq!(path, real);
        assert_eq!(args, ["/usr/sbin/setcap", CAPABILITY, real.to_str().unwrap()]);
    }

    #[test]
    fn a_copy_swapped_while_sudo_runs_is_not_called_granted() {
        let dir = tempfile::tempdir().unwrap();
        let copy = private_copy(dir.path());
        let other = dir.path().join("other");
        fs::write(&other, b"other").unwrap();

        let granted = grant(&copy, Some("/usr/bin/sudo"), Some(SETCAP[0]), |_, _, path| {
            fs::rename(&other, path)?;
            Ok(exited(0))
        });

        let refused = granted.unwrap().unwrap_err();
        assert!(refused.contains("replaced while sudo ran"), "{refused}");
    }

    #[test]
    fn a_failed_setcap_and_a_missing_sudo_are_not_called_granted() {
        let dir = tempfile::tempdir().unwrap();
        let copy = private_copy(dir.path());

        let failed = grant(&copy, Some("/usr/bin/sudo"), Some(SETCAP[0]), |_, _, _| {
            Ok(exited(1))
        });
        assert!(failed.unwrap().unwrap_err().contains("did not succeed"));

        let missing = grant(&copy, None, Some(SETCAP[0]), |_, _, _| {
            unreachable!("there is no sudo to run")
        });
        assert!(missing.unwrap().unwrap_err().contains("no sudo"));
    }

    #[test]
    fn setcap_is_named_by_a_fixed_absolute_path_and_never_looked_up() {
        let dir = tempfile::tempdir().unwrap();
        let copy = private_copy(dir.path());

        assert!(SETCAP.iter().all(|path| Path::new(path).is_absolute()));
        let missing = grant(&copy, Some("/usr/bin/sudo"), None, |_, _, _| {
            unreachable!("there is no setcap to run")
        });
        assert!(
            missing
                .unwrap()
                .unwrap_err()
                .contains("no setcap at /usr/sbin/setcap")
        );
    }

    #[test]
    fn sudo_is_the_first_fixed_path_that_exists() {
        let dir = tempfile::tempdir().unwrap();
        let wrapper = dir.path().join("wrappers-sudo");
        fs::write(&wrapper, b"sudo").unwrap();
        let missing = dir.path().join("usr-bin-sudo");
        let (wrapper, missing) = (wrapper.to_str().unwrap(), missing.to_str().unwrap());

        assert_eq!(first_present(&[missing, wrapper]), Some(wrapper));
        assert_eq!(first_present(&[wrapper, missing]), Some(wrapper));
        assert_eq!(first_present(&[missing]), None);
        assert_eq!(first_present(&[dir.path().to_str().unwrap()]), None);
        assert_eq!(first_present(&[]), None);
    }
}
