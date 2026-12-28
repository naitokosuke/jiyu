#![allow(clippy::print_stdout, reason = "the CLI talks to the user on the terminal")]

use std::path::{Component, Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, bail};
use http_body_util::{BodyExt, Empty};
use hyper::body::Bytes;
use hyper::{StatusCode, Uri, header};
use hyper_rustls::HttpsConnector;
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;

const RELEASES: &str = "https://github.com/naitokosuke/jiyu/releases";
const ARCHIVE: &str = "jiyu-aarch64-apple-darwin.tar.gz";
const REDIRECT_LIMIT: usize = 8;

type HttpsClient = Client<HttpsConnector<HttpConnector>, Empty<Bytes>>;

pub async fn run() -> anyhow::Result<ExitCode> {
    let binary = std::env::current_exe()
        .and_then(|path| path.canonicalize())
        .context("could not find the running jiyu binary")?;
    if is_homebrew(&binary) {
        println!("jiyu was installed with Homebrew; update it with `brew upgrade jiyu`");
        return Ok(ExitCode::SUCCESS);
    }
    if !cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        bail!("releases are built for Apple Silicon Macs only; build jiyu from the source here");
    }

    let current = env!("CARGO_PKG_VERSION");
    let client = client().await?;
    let latest = latest_tag(&client).await?;
    let Some(latest_version) = version_of(&latest) else {
        bail!("the latest release is tagged {latest}, which is not v<major>.<minor>.<patch>");
    };
    if !is_newer(
        latest_version,
        version_of(current).context("this jiyu's own version does not parse")?,
    ) {
        println!("jiyu {current} is the latest release");
        return Ok(ExitCode::SUCCESS);
    }

    println!("Downloading jiyu {latest}");
    let archive = fetch(&client, &format!("{RELEASES}/download/{latest}/{ARCHIVE}")).await?;
    let checksum = fetch(&client, &format!("{RELEASES}/download/{latest}/{ARCHIVE}.sha256")).await?;
    let checksum = String::from_utf8_lossy(&checksum);
    if !checksum_matches(&checksum, &archive) {
        bail!("{ARCHIVE} of {latest} does not match its checksum; nothing was changed");
    }
    replace(&binary, &archive).with_context(|| {
        format!(
            "could not replace {}; the jiyu there is unchanged, and {RELEASES} has the release to install by hand",
            binary.display()
        )
    })?;
    println!("Updated jiyu {current} to {latest} at {}", binary.display());
    println!("A running daemon moves to the new binary by itself");
    Ok(ExitCode::SUCCESS)
}

fn is_homebrew(binary: &Path) -> bool {
    binary
        .components()
        .any(|part| part == Component::Normal("Cellar".as_ref()))
}

fn version_of(text: &str) -> Option<(u64, u64, u64)> {
    let mut parts = text.strip_prefix('v').unwrap_or(text).split('.');
    let version = (
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
    );
    parts.next().is_none().then_some(version)
}

fn is_newer(latest: (u64, u64, u64), current: (u64, u64, u64)) -> bool {
    latest > current
}

fn tag_from_location(location: &str) -> Option<&str> {
    let tag = location.split_once("/releases/tag/")?.1;
    (!tag.is_empty() && !tag.contains('/')).then_some(tag)
}

fn checksum_matches(checksum_file: &str, archive: &[u8]) -> bool {
    let Some(expected) = checksum_file.split_whitespace().next() else {
        return false;
    };
    expected.eq_ignore_ascii_case(&jiyu_pki::outbound::sha256_hex(archive))
}

async fn client() -> anyhow::Result<HttpsClient> {
    let pem = tokio::task::spawn_blocking(jiyu_platform::trust::system_certificates)
        .await?
        .map_err(|err| anyhow::anyhow!("could not set up TLS: the OS's CAs could not be read: {err}"))?;
    let config = jiyu_pki::outbound::client_config(&pem)
        .map_err(|err| anyhow::anyhow!("could not set up TLS: {err}"))?;
    let connector = hyper_rustls::HttpsConnectorBuilder::new()
        .with_tls_config(config)
        .https_only()
        .enable_http1()
        .build();
    Ok(Client::builder(TokioExecutor::new()).build(connector))
}

async fn latest_tag(client: &HttpsClient) -> anyhow::Result<String> {
    let url = format!("{RELEASES}/latest");
    let response = client.get(url.parse()?).await.with_context(|| {
        format!("could not reach {url}; check the network connection and run `jiyu self-update` again")
    })?;
    let location = response
        .headers()
        .get(header::LOCATION)
        .and_then(|value| value.to_str().ok())
        .filter(|_| response.status().is_redirection());
    match location.and_then(tag_from_location) {
        Some(tag) => Ok(tag.to_owned()),
        None => bail!("{url} names no release ({})", response.status()),
    }
}

async fn fetch(client: &HttpsClient, url: &str) -> anyhow::Result<Bytes> {
    let mut uri: Uri = url.parse()?;
    for _ in 0..REDIRECT_LIMIT {
        let response = client.get(uri.clone()).await.with_context(|| {
            format!("could not reach {uri}; check the network connection and run `jiyu self-update` again")
        })?;
        let status = response.status();
        if status.is_redirection() {
            let location = response
                .headers()
                .get(header::LOCATION)
                .and_then(|value| value.to_str().ok())
                .with_context(|| format!("{uri} redirected without a location"))?;
            uri = location.parse()?;
            continue;
        }
        if status != StatusCode::OK {
            bail!("{url} answered {status}");
        }
        return Ok(response.into_body().collect().await?.to_bytes());
    }
    bail!("{url} redirected more than {REDIRECT_LIMIT} times")
}

fn replace(binary: &Path, archive: &[u8]) -> anyhow::Result<()> {
    let dir = binary.parent().context("the binary has no directory")?;
    let work = Work(dir.join(format!(".jiyu-update-{}", std::process::id())));
    std::fs::create_dir(&work.0).with_context(|| format!("creating {}", work.0.display()))?;
    let archive_path = work.0.join(ARCHIVE);
    std::fs::write(&archive_path, archive).with_context(|| format!("writing {}", archive_path.display()))?;
    let status = std::process::Command::new("tar")
        .arg("-xzf")
        .arg(&archive_path)
        .arg("-C")
        .arg(&work.0)
        .arg("jiyu")
        .status()
        .context("could not run tar")?;
    if !status.success() {
        bail!("tar could not unpack {ARCHIVE} ({status})");
    }
    let unpacked = work.0.join("jiyu");
    std::fs::set_permissions(&unpacked, std::os::unix::fs::PermissionsExt::from_mode(0o755))
        .with_context(|| format!("making {} executable", unpacked.display()))?;
    std::fs::rename(&unpacked, binary)
        .with_context(|| format!("moving the new jiyu to {}", binary.display()))?;
    Ok(())
}

struct Work(PathBuf);

impl Drop for Work {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_homebrew_binary_is_left_to_brew() {
        assert!(is_homebrew(Path::new("/opt/homebrew/Cellar/jiyu/0.1.0/bin/jiyu")));
        assert!(!is_homebrew(Path::new("/Users/me/.local/bin/jiyu")));
        assert!(!is_homebrew(Path::new("/Users/me/Cellarium/jiyu")));
    }

    #[test]
    fn versions_parse_with_or_without_the_v() {
        assert_eq!(version_of("v0.2.10"), Some((0, 2, 10)));
        assert_eq!(version_of("1.0.0"), Some((1, 0, 0)));
        assert_eq!(version_of("v1.0"), None);
        assert_eq!(version_of("v1.0.0.0"), None);
        assert_eq!(version_of("v1.0.0-rc.1"), None);
    }

    #[test]
    fn only_a_later_release_is_newer() {
        assert!(is_newer((0, 2, 0), (0, 1, 9)));
        assert!(is_newer((0, 10, 0), (0, 9, 0)));
        assert!(!is_newer((0, 1, 0), (0, 1, 0)));
        assert!(!is_newer((0, 1, 0), (0, 2, 0)));
    }

    #[test]
    fn the_latest_redirect_names_the_tag() {
        assert_eq!(
            tag_from_location("https://github.com/naitokosuke/jiyu/releases/tag/v0.1.0"),
            Some("v0.1.0")
        );
        assert_eq!(
            tag_from_location("https://github.com/naitokosuke/jiyu/releases"),
            None
        );
        assert_eq!(
            tag_from_location("https://github.com/naitokosuke/jiyu/releases/tag/"),
            None
        );
    }

    #[test]
    fn the_checksum_file_is_read_as_shasum_writes_it() {
        let archive = b"jiyu";
        let zeros = "0".repeat(64);
        assert!(!checksum_matches(&format!("{zeros}  {ARCHIVE}\n"), archive));
        let real = jiyu_pki::outbound::sha256_hex(archive);
        assert!(checksum_matches(&format!("{real}  {ARCHIVE}\n"), archive));
        assert!(checksum_matches(&real.to_uppercase(), archive));
        assert!(!checksum_matches("", archive));
    }

    #[test]
    fn replacing_swaps_the_binary_and_leaves_no_work_directory() {
        let dir = tempfile::tempdir().unwrap();
        let binary = dir.path().join("jiyu");
        std::fs::write(&binary, b"old").unwrap();
        let source = tempfile::tempdir().unwrap();
        std::fs::write(source.path().join("jiyu"), b"new").unwrap();
        let archive = source.path().join(ARCHIVE);
        let status = std::process::Command::new("tar")
            .arg("-czf")
            .arg(&archive)
            .arg("-C")
            .arg(source.path())
            .arg("jiyu")
            .status()
            .unwrap();
        assert!(status.success());

        replace(&binary, &std::fs::read(&archive).unwrap()).unwrap();

        assert_eq!(std::fs::read(&binary).unwrap(), b"new");
        let left: Vec<_> = std::fs::read_dir(dir.path()).unwrap().collect();
        assert_eq!(left.len(), 1);
    }
}

#[cfg(test)]
mod properties {
    use proptest::prelude::*;

    use super::*;

    proptest! {
        #![proptest_config(ProptestConfig { cases: 256, ..ProptestConfig::default() })]

        #[test]
        fn a_release_tag_is_read_as_its_version(
            major in any::<u64>(),
            minor in any::<u64>(),
            patch in any::<u64>(),
            v in any::<bool>(),
        ) {
            let tag = format!("{}{major}.{minor}.{patch}", if v { "v" } else { "" });
            prop_assert_eq!(version_of(&tag), Some((major, minor, patch)));
            let location = format!("https://github.com/naitokosuke/jiyu/releases/tag/{tag}");
            prop_assert_eq!(tag_from_location(&location), Some(tag.as_str()));
        }

        #[test]
        fn any_tag_read_as_a_version_is_written_by_that_version(tag in "\\PC{0,20}|v?[0-9]{1,3}(\\.[0-9]{1,3}){1,4}") {
            if let Some((major, minor, patch)) = version_of(&tag) {
                prop_assert_eq!(tag.trim_start_matches('v').split('.').count(), 3);
                prop_assert_eq!(version_of(&format!("v{major}.{minor}.{patch}")), Some((major, minor, patch)));
            }
        }

        #[test]
        fn any_redirect_names_one_tag_or_none(location in "\\PC{0,40}(/releases/tag/\\PC{0,10})?") {
            if let Some(tag) = tag_from_location(&location) {
                prop_assert!(!tag.is_empty());
                prop_assert!(!tag.contains('/'));
            }
        }

        #[test]
        fn a_checksum_file_matches_only_the_archive_it_was_written_for(
            archive in prop::collection::vec(any::<u8>(), 0..64),
            other in prop::collection::vec(any::<u8>(), 0..64),
            upper in any::<bool>(),
        ) {
            let digest = jiyu_pki::outbound::sha256_hex(&archive);
            let digest = if upper { digest.to_ascii_uppercase() } else { digest };
            let file = format!("{digest}  jiyu-aarch64-apple-darwin.tar.gz\n");
            prop_assert!(checksum_matches(&file, &archive));
            prop_assert_eq!(checksum_matches(&file, &other), archive == other);
        }
    }
}
