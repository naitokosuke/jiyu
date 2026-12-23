//! A project's config as approval sees it, and the file the approvals are
//! kept in (ADR 0016, ADR 0031).
//!
//! The record is `jiyu_core::approval`, which the core owns; this is the
//! disk around it. The daemon writes the record, and the CLI writes it
//! itself only when no daemon answers, as `jiyu register` does.
//!
//! A feature that needs approval asks [`approved`] for the project's config
//! and reads its settings from what that returns, so that what it uses is
//! the content that was approved and not whatever the file says a moment
//! later.

mod settings;

use std::path::{Path, PathBuf};

pub use jiyu_core::approval::{Approvals, Project, Standing};
pub use settings::{ApprovedSettings, Kind, needs_approval, summary, with_origin};

use crate::client;
use crate::store::{read_json_or_default, write_json};

/// A project's config file as it reads now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectFile {
    pub path: PathBuf,
    /// The content `project.digest` is the digest of.
    pub text: String,
    pub project: Project,
}

impl ProjectFile {
    pub fn needs_approval(&self) -> bool {
        needs_approval(&self.path, &self.text)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApprovedProjectFile(ProjectFile);

impl ApprovedProjectFile {
    pub fn file(&self) -> &ProjectFile {
        &self.0
    }

    pub fn settings(&self) -> ApprovedSettings {
        ApprovedSettings::of(&self.0)
    }
}

/// The directory whose config applies to `dir`: the root of its worktree,
/// or outside Git the directory itself.
pub fn root(dir: &Path) -> PathBuf {
    let place = jiyu_detect::git::place(dir);
    place.worktree.unwrap_or(place.dir)
}

/// `None` when the project has no config file, which asks for no approval.
pub fn read(root: &Path) -> Option<ProjectFile> {
    let (path, bytes) = crate::projectfile::load(root)?;
    Some(file_of(root, path, &bytes))
}

pub fn checked(root: &Path) -> Result<Option<ProjectFile>, crate::projectfile::Refused> {
    Ok(crate::projectfile::read(root)?.map(|(path, bytes)| file_of(root, path, &bytes)))
}

pub(crate) fn file_of(root: &Path, path: PathBuf, bytes: &[u8]) -> ProjectFile {
    ProjectFile {
        project: Project {
            root: root.to_owned(),
            repository: jiyu_detect::git::repository(root),
            digest: digest(bytes),
        },
        text: String::from_utf8_lossy(bytes).into_owned(),
        path,
    }
}

/// The project's config, when the user approved it as it reads now.
pub fn approved(approvals: &Approvals, root: &Path) -> Option<ApprovedProjectFile> {
    read(root)
        .filter(|file| approvals.approves(&file.project))
        .map(ApprovedProjectFile)
}

pub(crate) fn digest(bytes: &[u8]) -> String {
    use std::fmt::Write;

    aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, bytes)
        .as_ref()
        .iter()
        .fold(String::new(), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        })
}

/// Records the change through the daemon, or in the file when no daemon
/// answers, and says how the project stands after it.
pub async fn approve(change: &jiyu_api::Approve) -> anyhow::Result<Standing> {
    approve_at(&jiyu_platform::paths::control_socket()?, &path()?, change).await
}

pub async fn approve_at(
    socket: &Path,
    record: &Path,
    change: &jiyu_api::Approve,
) -> anyhow::Result<Standing> {
    client::or_offline(client::approve(socket, change), || {
        let mut approvals = load_from(record);
        if approvals.apply(
            change.project.clone(),
            change.rewritten_from.as_deref(),
            crate::daemon::starts::now(),
        ) {
            write_json(record, &approvals)?;
        }
        Ok(approvals.standing(&change.project))
    })
    .await
}

/// The approvals as the daemon holds them, or as the file has them when no
/// daemon answers.
pub async fn current() -> anyhow::Result<Approvals> {
    let socket = jiyu_platform::paths::control_socket()?;
    client::or_offline(client::approvals(&socket), || Ok(load())).await
}

/// A missing or unreadable file means nothing is approved, which asks the
/// user again rather than trusting a record that cannot be read.
pub fn load() -> Approvals {
    path().map_or_default(|path| load_from(&path))
}

pub fn load_from(path: &Path) -> Approvals {
    read_json_or_default(path)
}

/// In the data directory, which `jiyu uninstall` removes; never in the
/// repository (ADR 0016).
pub fn path() -> anyhow::Result<PathBuf> {
    Ok(jiyu_platform::paths::data_dir()?.join("approvals.json"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_digest_is_sha256_of_the_bytes() {
        assert_eq!(
            digest(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn outside_git_the_root_is_the_directory_itself() {
        let dir = tempfile::tempdir().unwrap();
        let here = std::fs::canonicalize(dir.path()).unwrap();
        assert_eq!(root(&here), here);
    }

    #[test]
    fn a_project_without_a_config_has_nothing_to_approve() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read(dir.path()), None);
    }

    #[test]
    fn the_file_read_is_the_one_the_settings_come_from() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("jiyu.json"), "{}").unwrap();
        std::fs::write(dir.path().join("jiyu.toml"), "[services]\nweb = 5173\n").unwrap();
        let file = read(dir.path()).expect("a config");
        assert_eq!(file.path, dir.path().join("jiyu.toml"));
        assert_eq!(file.text, "[services]\nweb = 5173\n");
        assert_eq!(file.project.repository, None);
    }

    #[test]
    fn only_the_content_approved_is_handed_to_a_feature() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("jiyu.toml");
        std::fs::write(&config, "[services]\nweb = 5173\n").unwrap();
        let mut approvals = Approvals::default();
        assert_eq!(approved(&approvals, dir.path()), None);

        approvals.approve(read(dir.path()).unwrap().project, 1);
        let file = approved(&approvals, dir.path()).expect("approved as it reads");
        assert_eq!(file.file().text, "[services]\nweb = 5173\n");

        std::fs::write(&config, "[services]\nweb = 3000\n").unwrap();
        assert_eq!(approved(&approvals, dir.path()), None, "an edit turns it off");
    }

    const EVERY_GATED_SETTING: &str = "intercept = [\"api.dev.example.com\"]\n\
         [services]\nweb = 5173\n\
         [unified_origin]\norigin = \"http://localhost:3000\"\n\
         [rewrite.api]\norigin = \"http://localhost:3000\"\n\
         [cors]\nallow = [\"api\"]\n\
         [forward]\n\"/api\" = \"https://dev-api.example.com\"\n";

    #[test]
    fn an_unapproved_file_hands_out_only_the_settings_that_need_no_approval() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("jiyu.toml"), EVERY_GATED_SETTING).unwrap();
        let file = read(dir.path()).unwrap();
        assert!(file.needs_approval());
        assert_eq!(approved(&Approvals::default(), dir.path()), None);

        let open = serde_json::to_value(crate::config::project_config(dir.path())).unwrap();
        assert_eq!(
            open.as_object().unwrap().keys().collect::<Vec<_>>(),
            ["dev_commands", "ignore", "services"]
        );
        assert_eq!(open["services"]["web"], 5173);
    }

    #[test]
    fn the_settings_that_need_approval_come_from_the_content_approved() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("jiyu.toml");
        std::fs::write(&config, EVERY_GATED_SETTING).unwrap();
        let mut approvals = Approvals::default();
        approvals.approve(read(dir.path()).unwrap().project, 1);

        let settings = approved(&approvals, dir.path()).unwrap().settings();
        assert_eq!(
            settings.unified_origin().origin.as_deref(),
            Some("http://localhost:3000")
        );
        assert_eq!(settings.intercept(), ["api.dev.example.com"]);
        let proxy = settings.proxy();
        assert_eq!(
            proxy.rewrites["api"].origin.as_deref(),
            Some("http://localhost:3000")
        );
        assert_eq!(proxy.allow_cors, ["api"]);
        assert_eq!(proxy.forwards["/api"], "https://dev-api.example.com");

        std::fs::write(&config, EVERY_GATED_SETTING.replace("dev-api", "elsewhere")).unwrap();
        assert_eq!(
            approved(&approvals, dir.path()),
            None,
            "an edit hands out nothing"
        );
    }

    #[tokio::test]
    async fn with_no_daemon_the_cli_keeps_the_record_and_it_reads_back() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("run/jiyu.sock");
        let record = dir.path().join("data/approvals.json");
        let project = Project {
            root: "/src/shop".into(),
            repository: None,
            digest: "a".into(),
        };
        let setup = jiyu_api::Approve {
            project: project.clone(),
            rewritten_from: None,
        };
        assert_eq!(
            approve_at(&socket, &record, &setup).await.unwrap(),
            Standing::Approved
        );
        assert!(
            load_from(&record).approves(&project),
            "a daemon started later reads it"
        );
        assert_eq!(
            std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(&record).unwrap().permissions())
                & 0o777,
            0o600
        );

        let by_hand_then_jiyu = jiyu_api::Approve {
            project: Project {
                digest: "c".into(),
                ..project.clone()
            },
            rewritten_from: Some("b".into()),
        };
        assert_eq!(
            approve_at(&socket, &record, &by_hand_then_jiyu).await.unwrap(),
            Standing::Changed
        );
        assert!(load_from(&record).approves(&project), "the record is as it was");
    }

    fn answer_503_once(socket: &Path) -> tokio::task::JoinHandle<()> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
        let listener = tokio::net::UnixListener::bind(socket).unwrap();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut read = Vec::new();
            let mut buf = [0u8; 4096];
            loop {
                let n = stream.read(&mut buf).await.unwrap();
                read.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&read);
                let Some((head, body)) = text.split_once("\r\n\r\n") else {
                    assert!(n > 0, "the request ended before its headers");
                    continue;
                };
                let length = head
                    .lines()
                    .find_map(|line| {
                        line.to_ascii_lowercase()
                            .strip_prefix("content-length:")
                            .map(str::to_owned)
                    })
                    .and_then(|value| value.trim().parse::<usize>().ok())
                    .unwrap_or(0);
                if body.len() >= length || n == 0 {
                    break;
                }
            }
            stream
                .write_all(
                    b"HTTP/1.1 503 Service Unavailable\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
                )
                .await
                .unwrap();
        })
    }

    #[tokio::test]
    async fn a_daemon_that_answers_an_error_fails_the_approval_and_leaves_the_record_alone() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("run/jiyu.sock");
        let record = dir.path().join("data/approvals.json");
        let served = answer_503_once(&socket);
        let change = jiyu_api::Approve {
            project: Project {
                root: "/src/shop".into(),
                repository: None,
                digest: "a".into(),
            },
            rewritten_from: None,
        };

        let err = approve_at(&socket, &record, &change).await.unwrap_err();

        let said = format!("{err:#}");
        assert!(said.contains("503"), "{said}");
        assert!(said.contains(jiyu_api::APPROVALS_PATH), "{said}");
        assert!(!record.exists(), "the daemon's copy would overwrite it");
        served.await.unwrap();
    }

    #[test]
    fn the_record_is_among_the_files_uninstall_removes() {
        assert!(
            path()
                .unwrap()
                .starts_with(jiyu_platform::paths::data_dir().unwrap())
        );
    }
}
