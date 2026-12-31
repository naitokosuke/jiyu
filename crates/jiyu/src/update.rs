#![allow(clippy::print_stdout, reason = "the CLI talks to the user on the terminal")]

use std::path::{Component, Path, PathBuf};
use std::process::{Command, ExitCode, Output, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use http_body_util::{BodyExt, Empty, Limited};
use hyper::body::{Body, Bytes};
use hyper::http::uri::Scheme;
use hyper::{StatusCode, Uri, header};
use hyper_rustls::HttpsConnector;
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;

use crate::provenance::{ARCHIVE, BUNDLE};

const RELEASES: &str = "https://github.com/naitokosuke/jiyu/releases";
const REDIRECT_LIMIT: usize = 8;
const RELEASE_HOSTS: [&str; 3] = [
    "github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
];
const ARCHIVE_LIMIT: usize = 64 * 1024 * 1024;
const BUNDLE_LIMIT: usize = 1024 * 1024;
const CHECKSUM_LIMIT: usize = 4 * 1024;
const VERSION_TIMEOUT: Duration = Duration::from_secs(30);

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
    let download = |name: &str| format!("{RELEASES}/download/{latest}/{name}");
    let archive = fetch(&client, &download(ARCHIVE), ARCHIVE_LIMIT).await?;
    let checksum = fetch(&client, &download(&format!("{ARCHIVE}.sha256")), CHECKSUM_LIMIT).await?;
    let checksum = String::from_utf8_lossy(&checksum);
    if !checksum_matches(&checksum, &archive) {
        bail!("{ARCHIVE} of {latest} does not match its checksum; nothing was changed");
    }
    let bundle = match fetch(&client, &download(BUNDLE), BUNDLE_LIMIT).await {
        Ok(bundle) => bundle,
        Err(err) if err.is::<Missing>() => bail!(
            "{latest} has no signature bundle ({BUNDLE}); nothing was changed. Install it by hand from {RELEASES} after checking it with gh attestation verify"
        ),
        Err(err) => {
            return Err(err.context(format!(
                "could not download {BUNDLE} of {latest}; nothing was changed"
            )));
        }
    };
    crate::provenance::verify(&latest, &archive, &bundle)
        .map_err(|err| anyhow::anyhow!("{err}. {RELEASES} has the release to install by hand"))?;
    replace(&binary, &archive, latest_version).with_context(|| {
        format!(
            "could not replace {}; the jiyu there is unchanged, and {RELEASES} has the release to install by hand",
            binary.display()
        )
    })?;
    println!("Updated jiyu {current} to {latest} at {}", binary.display());
    println!("A running daemon moves to the new binary by itself");
    Ok(ExitCode::SUCCESS)
}

pub fn verify_release(tag: &str, archive: &Path, bundle: &Path) -> anyhow::Result<ExitCode> {
    if version_of(tag).is_none() || !tag.starts_with('v') {
        bail!("{tag} is not a release tag of the form v<major>.<minor>.<patch>");
    }
    let read = |path: &Path| std::fs::read(path).with_context(|| format!("reading {}", path.display()));
    crate::provenance::verify(tag, &read(archive)?, &read(bundle)?)?;
    println!(
        "{} is what release.yml built from {tag}, as {} attests",
        archive.display(),
        bundle.display()
    );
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
        number(parts.next()?)?,
        number(parts.next()?)?,
        number(parts.next()?)?,
    );
    parts.next().is_none().then_some(version)
}

fn number(part: &str) -> Option<u64> {
    let canonical = !part.is_empty()
        && part.bytes().all(|byte| byte.is_ascii_digit())
        && (part == "0" || !part.starts_with('0'));
    canonical.then(|| part.parse().ok()).flatten()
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

fn is_release_host(uri: &Uri) -> bool {
    uri.scheme() == Some(&Scheme::HTTPS)
        && uri.port_u16().is_none_or(|port| port == 443)
        && uri.host().is_some_and(|host| RELEASE_HOSTS.contains(&host))
}

fn shown(uri: &Uri) -> String {
    match (uri.scheme_str(), uri.authority()) {
        (Some(scheme), Some(authority)) => format!("{scheme}://{authority}{}", uri.path()),
        _ => uri.path().to_owned(),
    }
}

async fn fetch(client: &HttpsClient, url: &str, limit: usize) -> anyhow::Result<Bytes> {
    let mut uri: Uri = url.parse()?;
    for _ in 0..REDIRECT_LIMIT {
        if !is_release_host(&uri) {
            bail!(
                "{url} led to {}, which is not one of GitHub's release hosts",
                shown(&uri)
            );
        }
        let response = client.get(uri.clone()).await.with_context(|| {
            format!(
                "could not reach {}; check the network connection and run `jiyu self-update` again",
                shown(&uri)
            )
        })?;
        let status = response.status();
        if status.is_redirection() {
            let location = response
                .headers()
                .get(header::LOCATION)
                .and_then(|value| value.to_str().ok())
                .with_context(|| format!("{} redirected without a location", shown(&uri)))?;
            uri = location.parse()?;
            continue;
        }
        if status != StatusCode::OK {
            if status == StatusCode::NOT_FOUND {
                return Err(Missing(url.to_owned()).into());
            }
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

fn reports_version(output: &[u8], version: (u64, u64, u64)) -> bool {
    let (major, minor, patch) = version;
    output == format!("jiyu {major}.{minor}.{patch}\n").as_bytes()
}

fn replace(binary: &Path, archive: &[u8], version: (u64, u64, u64)) -> anyhow::Result<()> {
    let dir = binary.parent().context("the binary has no directory")?;
    let work = Work(dir.join(format!(".jiyu-update-{}", std::process::id())));
    std::os::unix::fs::DirBuilderExt::mode(&mut std::fs::DirBuilder::new(), 0o700)
        .create(&work.0)
        .with_context(|| format!("creating {}", work.0.display()))?;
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
    let metadata =
        std::fs::symlink_metadata(&unpacked).with_context(|| format!("{ARCHIVE} holds no jiyu"))?;
    if !metadata.file_type().is_file() {
        bail!("jiyu in {ARCHIVE} is not a regular file");
    }
    std::fs::set_permissions(&unpacked, std::os::unix::fs::PermissionsExt::from_mode(0o755))
        .with_context(|| format!("making {} executable", unpacked.display()))?;
    let reported = run_version(&unpacked, VERSION_TIMEOUT)?;
    if !reported.status.success() || !reports_version(&reported.stdout, version) {
        bail!(
            "the archive contains {}, not jiyu {}.{}.{}; nothing was changed",
            String::from_utf8_lossy(&reported.stdout).trim(),
            version.0,
            version.1,
            version.2
        );
    }
    std::fs::rename(&unpacked, binary)
        .with_context(|| format!("moving the new jiyu to {}", binary.display()))?;
    Ok(())
}

fn run_version(binary: &Path, timeout: Duration) -> anyhow::Result<Output> {
    let mut child = Command::new(binary)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("could not run {} --version", binary.display()))?;
    let deadline = Instant::now() + timeout;
    while child.try_wait()?.is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            bail!(
                "{} --version did not finish within {} ms; nothing was changed",
                binary.display(),
                timeout.as_millis()
            );
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok(child.wait_with_output()?)
}

#[derive(Debug)]
struct Missing(String);

impl std::fmt::Display for Missing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} answered 404 Not Found", self.0)
    }
}

impl std::error::Error for Missing {}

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

    fn archive_of(script: &str) -> (tempfile::TempDir, Vec<u8>) {
        let source = tempfile::tempdir().unwrap();
        std::fs::write(source.path().join("jiyu"), script).unwrap();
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
        let bytes = std::fs::read(&archive).unwrap();
        (source, bytes)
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
        let script = "#!/bin/sh\necho jiyu 0.3.0\n";
        let (_source, archive) = archive_of(script);

        replace(&binary, &archive, (0, 3, 0)).unwrap();

        assert_eq!(std::fs::read_to_string(&binary).unwrap(), script);
        only_the_binary_is_left(dir.path());
    }

    #[test]
    fn a_binary_that_reports_another_version_is_not_installed() {
        let (dir, binary) = installed();
        let (_source, archive) = archive_of("#!/bin/sh\necho jiyu 0.2.0\n");

        let err = replace(&binary, &archive, (0, 3, 0)).unwrap_err();

        assert!(err.to_string().contains("jiyu 0.2.0, not jiyu 0.3.0"), "{err}");
        assert_eq!(std::fs::read(&binary).unwrap(), b"old");
        only_the_binary_is_left(dir.path());
    }

    #[test]
    fn a_symlinked_binary_in_the_archive_is_not_installed() {
        let (dir, binary) = installed();
        let source = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink("/bin/sh", source.path().join("jiyu")).unwrap();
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

        let err = replace(&binary, &std::fs::read(&archive).unwrap(), (0, 3, 0)).unwrap_err();

        assert!(err.to_string().contains("is not a regular file"), "{err}");
        assert_eq!(std::fs::read(&binary).unwrap(), b"old");
        only_the_binary_is_left(dir.path());
    }

    #[test]
    fn an_archive_tar_cannot_unpack_is_not_installed() {
        let (dir, binary) = installed();

        let err = replace(&binary, b"not a gzip archive", (0, 3, 0)).unwrap_err();

        assert!(err.to_string().contains("tar could not unpack"), "{err}");
        assert_eq!(std::fs::read(&binary).unwrap(), b"old");
        only_the_binary_is_left(dir.path());
    }

    #[test]
    fn the_version_must_be_exactly_what_clap_prints() {
        assert!(reports_version(b"jiyu 0.3.0\n", (0, 3, 0)));
        assert!(!reports_version(b"jiyu 0.3.0", (0, 3, 0)));
        assert!(!reports_version(b"jiyu 0.3.01\n", (0, 3, 0)));
        assert!(!reports_version(b"jiyu 0.3.0\njiyu 0.4.0\n", (0, 3, 0)));
        assert!(!reports_version(b"", (0, 3, 0)));
    }

    #[test]
    fn a_binary_that_hangs_on_version_is_killed_and_refused() {
        let dir = tempfile::tempdir().unwrap();
        let binary = dir.path().join("jiyu");
        std::fs::write(&binary, b"#!/bin/sh\nexec sleep 30\n").unwrap();
        std::fs::set_permissions(&binary, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        let started = Instant::now();

        let err = run_version(&binary, Duration::from_millis(200)).unwrap_err();

        assert!(started.elapsed() < Duration::from_secs(10));
        assert!(err.to_string().contains("did not finish within 200 ms"), "{err}");
    }

    #[test]
    fn a_version_part_must_be_plain_digits_without_leading_zeros() {
        assert_eq!(version_of("v0.10.0"), Some((0, 10, 0)));
        assert_eq!(version_of("v01.0.0"), None);
        assert_eq!(version_of("v0.+1.0"), None);
        assert_eq!(version_of("v0..0"), None);
        assert_eq!(version_of("v0.1. 0"), None);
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

    #[test]
    fn a_signed_download_url_is_shown_without_its_query() {
        let uri: Uri = "https://release-assets.githubusercontent.com/a/b?sig=secret&se=1"
            .parse()
            .unwrap();
        assert_eq!(shown(&uri), "https://release-assets.githubusercontent.com/a/b");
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
