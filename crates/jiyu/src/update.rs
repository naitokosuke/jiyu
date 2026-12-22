#![allow(clippy::print_stdout, reason = "the CLI talks to the user on the terminal")]

use std::path::{Component, Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, bail};
use aws_lc_rs::signature::{ED25519, UnparsedPublicKey};
use http_body_util::{BodyExt, Empty, Limited};
use hyper::body::{Body, Bytes};
use hyper::http::uri::Scheme;
use hyper::{StatusCode, Uri, header};
use hyper_rustls::HttpsConnector;
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;

const RELEASES: &str = "https://github.com/naitokosuke/jiyu/releases";
const ARCHIVE: &str = "jiyu-aarch64-apple-darwin.tar.gz";
const REDIRECT_LIMIT: usize = 8;
const RELEASE_HOSTS: [&str; 3] = [
    "github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
];
const ARCHIVE_LIMIT: usize = 64 * 1024 * 1024;
const SIGNATURE_LIMIT: usize = 1024;
const RELEASE_KEY: &str = "0000000000000000000000000000000000000000000000000000000000000000";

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
    let by_hand = format!("nothing was changed; {RELEASES}/tag/{latest} has the release to install by hand");
    let archive = fetch(
        &client,
        &format!("{RELEASES}/download/{latest}/{ARCHIVE}"),
        ARCHIVE_LIMIT,
    )
    .await?;
    let signature = fetch(
        &client,
        &format!("{RELEASES}/download/{latest}/{ARCHIVE}.sig"),
        SIGNATURE_LIMIT,
    )
    .await
    .with_context(|| format!("could not get the signature of {ARCHIVE}; {by_hand}"))?;
    if let Err(problem) = verify(RELEASE_KEY, &latest, &archive, &signature) {
        bail!("{ARCHIVE} of {latest} {problem}; {by_hand}");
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

fn signed_message(tag: &str, archive: &[u8]) -> String {
    format!(
        "jiyu release {tag} {ARCHIVE} {}",
        jiyu_pki::outbound::sha256_hex(archive)
    )
}

fn verify(key: &str, tag: &str, archive: &[u8], signature: &[u8]) -> Result<(), &'static str> {
    let key = hex_bytes(key)
        .filter(|key| key.len() == 32 && key.iter().any(|byte| *byte != 0))
        .ok_or("cannot be checked, because this jiyu was built without the release signing key")?;
    UnparsedPublicKey::new(&ED25519, key)
        .verify(signed_message(tag, archive).as_bytes(), signature)
        .map_err(|_| "does not carry a valid signature from the jiyu release key")
}

fn hex_bytes(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(text.get(at..at + 2)?, 16).ok())
        .collect()
}

async fn client() -> anyhow::Result<HttpsClient> {
    let pem = tokio::task::spawn_blocking(jiyu_platform::trust::system_certificates)
        .await?
        .context("could not read the OS's CAs to set up TLS")?;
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

fn is_release_host(uri: &Uri) -> bool {
    uri.scheme() == Some(&Scheme::HTTPS)
        && uri.port_u16().is_none_or(|port| port == 443)
        && uri.host().is_some_and(|host| RELEASE_HOSTS.contains(&host))
}

async fn fetch(client: &HttpsClient, url: &str, limit: usize) -> anyhow::Result<Bytes> {
    let mut uri: Uri = url.parse()?;
    for _ in 0..REDIRECT_LIMIT {
        if !is_release_host(&uri) {
            bail!("{url} led to {uri}, which is not one of GitHub's release hosts");
        }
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
        return read_capped(response.into_body(), limit)
            .await
            .with_context(|| format!("reading {url}"));
    }
    bail!("{url} redirected more than {REDIRECT_LIMIT} times")
}

async fn read_capped<B>(body: B, limit: usize) -> anyhow::Result<Bytes>
where
    B: Body,
    B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    match Limited::new(body, limit).collect().await {
        Ok(collected) => Ok(collected.to_bytes()),
        Err(err) if err.is::<http_body_util::LengthLimitError>() => {
            bail!("it is larger than {limit} bytes, more than any jiyu release needs")
        }
        Err(err) => Err(anyhow::anyhow!(err)),
    }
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
    let kind = std::fs::symlink_metadata(&unpacked)
        .with_context(|| format!("reading {}", unpacked.display()))?
        .file_type();
    if !kind.is_file() {
        bail!("the jiyu in {ARCHIVE} is not a regular file");
    }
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
    use std::fmt::Write;
    use std::os::unix::fs::PermissionsExt;

    use aws_lc_rs::signature::{Ed25519KeyPair, KeyPair};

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

    fn release_key() -> (Ed25519KeyPair, String) {
        let pair = Ed25519KeyPair::generate().unwrap();
        let public = pair
            .public_key()
            .as_ref()
            .iter()
            .fold(String::new(), |mut hex, byte| {
                let _ = write!(hex, "{byte:02x}");
                hex
            });
        (pair, public)
    }

    #[test]
    fn a_release_signed_with_the_key_verifies() {
        let (pair, public) = release_key();
        let archive = b"archive";
        let signature = pair.sign(signed_message("v0.2.0", archive).as_bytes());
        assert_eq!(verify(&public, "v0.2.0", archive, signature.as_ref()), Ok(()));
    }

    #[test]
    fn the_signed_message_names_the_tag_the_archive_and_its_digest() {
        assert_eq!(
            signed_message("v0.2.0", b"abc"),
            format!(
                "jiyu release v0.2.0 {ARCHIVE} ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
            )
        );
    }

    #[test]
    fn a_changed_archive_fails_verification() {
        let (pair, public) = release_key();
        let signature = pair.sign(signed_message("v0.2.0", b"archive").as_bytes());
        assert!(verify(&public, "v0.2.0", b"archivf", signature.as_ref()).is_err());
    }

    #[test]
    fn an_older_release_served_under_a_newer_tag_fails_verification() {
        let (pair, public) = release_key();
        let signature = pair.sign(signed_message("v0.1.0", b"archive").as_bytes());
        assert!(verify(&public, "v0.2.0", b"archive", signature.as_ref()).is_err());
    }

    #[test]
    fn a_signature_from_another_key_fails_verification() {
        let (_, public) = release_key();
        let (other, _) = release_key();
        let signature = other.sign(signed_message("v0.2.0", b"archive").as_bytes());
        assert!(verify(&public, "v0.2.0", b"archive", signature.as_ref()).is_err());
    }

    #[test]
    fn a_truncated_or_empty_signature_fails_verification() {
        let (pair, public) = release_key();
        let signature = pair.sign(signed_message("v0.2.0", b"archive").as_bytes());
        assert!(verify(&public, "v0.2.0", b"archive", &signature.as_ref()[..63]).is_err());
        assert!(verify(&public, "v0.2.0", b"archive", b"").is_err());
    }

    #[test]
    fn a_build_without_a_release_key_verifies_nothing() {
        let (pair, _) = release_key();
        let signature = pair.sign(signed_message("v0.2.0", b"archive").as_bytes());
        for key in [RELEASE_KEY, "", "abc", "zz"] {
            assert!(verify(key, "v0.2.0", b"archive", signature.as_ref()).is_err());
        }
    }

    #[test]
    fn only_github_release_hosts_over_https_are_followed() {
        let uri = |text: &str| text.parse::<Uri>().unwrap();
        assert!(is_release_host(&uri(&format!(
            "{RELEASES}/download/v0.2.0/{ARCHIVE}"
        ))));
        assert!(is_release_host(&uri(
            "https://release-assets.githubusercontent.com/x?y=z"
        )));
        assert!(is_release_host(&uri(
            "https://objects.githubusercontent.com:443/x"
        )));
        assert!(!is_release_host(&uri("http://github.com/x")));
        assert!(!is_release_host(&uri("https://github.com:8443/x")));
        assert!(!is_release_host(&uri("https://github.com.example.com/x")));
        assert!(!is_release_host(&uri("https://example.com/x")));
        assert!(!is_release_host(&uri("/relative")));
    }

    #[tokio::test]
    async fn a_body_up_to_the_limit_is_read() {
        let body = http_body_util::Full::new(Bytes::from_static(b"12345678"));
        assert_eq!(
            read_capped(body, 8).await.unwrap(),
            Bytes::from_static(b"12345678")
        );
    }

    #[tokio::test]
    async fn a_body_over_the_limit_is_refused() {
        let body = http_body_util::Full::new(Bytes::from_static(b"123456789"));
        let err = read_capped(body, 8).await.unwrap_err();
        assert!(err.to_string().contains("larger than 8 bytes"), "{err}");
    }

    fn archive_of(source: &Path) -> Vec<u8> {
        let archive = source.parent().unwrap().join(ARCHIVE);
        let status = std::process::Command::new("tar")
            .arg("-czf")
            .arg(&archive)
            .arg("-C")
            .arg(source)
            .arg("jiyu")
            .status()
            .unwrap();
        assert!(status.success());
        std::fs::read(&archive).unwrap()
    }

    fn installed() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let binary = dir.path().join("jiyu");
        std::fs::write(&binary, b"old").unwrap();
        (dir, binary)
    }

    fn only_the_binary_is_left(dir: &Path) {
        let left: Vec<_> = std::fs::read_dir(dir).unwrap().collect();
        assert_eq!(left.len(), 1);
    }

    #[test]
    fn replacing_swaps_the_binary_and_leaves_no_work_directory() {
        let (dir, binary) = installed();
        let source = tempfile::tempdir().unwrap();
        std::fs::create_dir(source.path().join("src")).unwrap();
        std::fs::write(source.path().join("src/jiyu"), b"new").unwrap();

        replace(&binary, &archive_of(&source.path().join("src"))).unwrap();

        assert_eq!(std::fs::read(&binary).unwrap(), b"new");
        only_the_binary_is_left(dir.path());
    }

    #[test]
    fn a_symlink_member_is_refused_and_its_target_is_untouched() {
        let (dir, binary) = installed();
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("target");
        std::fs::write(&target, b"outside").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600)).unwrap();
        let source = tempfile::tempdir().unwrap();
        std::fs::create_dir(source.path().join("src")).unwrap();
        std::os::unix::fs::symlink(&target, source.path().join("src/jiyu")).unwrap();

        let err = replace(&binary, &archive_of(&source.path().join("src"))).unwrap_err();

        assert!(err.to_string().contains("not a regular file"), "{err}");
        assert_eq!(std::fs::read(&binary).unwrap(), b"old");
        let kind = std::fs::symlink_metadata(&binary).unwrap().file_type();
        assert!(kind.is_file());
        assert_eq!(std::fs::read(&target).unwrap(), b"outside");
        assert_eq!(
            std::fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o600
        );
        only_the_binary_is_left(dir.path());
    }

    #[test]
    fn a_directory_member_is_refused() {
        let (dir, binary) = installed();
        let source = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(source.path().join("src/jiyu")).unwrap();
        std::fs::write(source.path().join("src/jiyu/inside"), b"new").unwrap();

        let err = replace(&binary, &archive_of(&source.path().join("src"))).unwrap_err();

        assert!(err.to_string().contains("not a regular file"), "{err}");
        assert_eq!(std::fs::read(&binary).unwrap(), b"old");
        only_the_binary_is_left(dir.path());
    }
}
