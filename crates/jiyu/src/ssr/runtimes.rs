#[derive(Debug, PartialEq, Eq)]
pub struct Runtime {
    pub name: &'static str,
    pub version: String,
    pub problem: Option<String>,
    pub trust_store: bool,
}

pub fn runtimes(trusted: bool) -> Vec<Runtime> {
    installed(version_of, trusted)
}

fn installed(version_of: impl Fn(&str, &[&str]) -> Option<String>, trusted: bool) -> Vec<Runtime> {
    let mut found = Vec::new();
    if let Some(version) = version_of("bun", &["--version"]) {
        let problem = bun_problem(&version);
        found.push(Runtime {
            name: "Bun",
            version,
            problem,
            trust_store: false,
        });
    }
    if let Some(output) = version_of("go", &["version"]) {
        let version = go_version(&output).to_owned();
        let problem = go_problem(&version, cfg!(target_os = "macos"), trusted);
        let trust_store = go_reads_only_the_trust_store(&version, cfg!(target_os = "macos"));
        found.push(Runtime {
            name: "Go",
            version,
            problem,
            trust_store,
        });
    }
    if let Some(output) = version_of("java", &["-version"]) {
        found.push(Runtime {
            name: "Java",
            version: output.lines().next().unwrap_or_default().to_owned(),
            problem: (!trusted).then(|| {
                "Java takes no CA variable; trust jiyu's CA with keytool, or with `jiyu trust` \
                 where Java reads the OS trust store"
                    .to_owned()
            }),
            trust_store: true,
        });
    }
    found
}

fn version_of(program: &str, args: &[&str]) -> Option<String> {
    let output = std::process::Command::new(program).args(args).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = if output.stdout.is_empty() {
        output.stderr
    } else {
        output.stdout
    };
    Some(String::from_utf8_lossy(&text).trim().to_owned())
}

fn go_version(output: &str) -> &str {
    output
        .split_whitespace()
        .find_map(|w| {
            w.strip_prefix("go")
                .filter(|v| v.starts_with(|c: char| c.is_ascii_digit()))
        })
        .unwrap_or(output)
}

fn parse_version(version: &str) -> (u32, u32, u32) {
    let mut parts = version.split('.').map(|p| {
        p.chars()
            .take_while(char::is_ascii_digit)
            .collect::<String>()
            .parse()
            .unwrap_or(0)
    });
    (
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
    )
}

pub fn bun_problem(version: &str) -> Option<String> {
    let v = parse_version(version);
    let bad = v < (1, 2, 3) || ((1, 3, 0)..(1, 3, 2)).contains(&v);
    bad.then(|| format!("Bun {version} misses NODE_EXTRA_CA_CERTS; upgrade to 1.3.2 or later"))
}

fn go_problem(version: &str, macos: bool, trusted: bool) -> Option<String> {
    (go_reads_only_the_trust_store(version, macos) && !trusted).then(|| {
        format!("Go {version} on macOS ignores SSL_CERT_FILE; run `jiyu trust` or use Go 1.27 or later")
    })
}

fn go_reads_only_the_trust_store(version: &str, macos: bool) -> bool {
    macos && parse_version(version) < (1, 27, 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_runtimes_installed_are_listed_with_their_versions() {
        let none = |_: &str, _: &[&str]| None;
        assert!(installed(none, true).is_empty());

        let all = |program: &str, _: &[&str]| {
            Some(match program {
                "bun" => "1.3.5".to_owned(),
                "go" => "go version go1.27.0 linux/amd64".to_owned(),
                _ => "openjdk version \"25\"\nOpenJDK Runtime Environment".to_owned(),
            })
        };
        let listed: Vec<_> = installed(all, true)
            .into_iter()
            .map(|runtime| (runtime.name, runtime.version, runtime.problem))
            .collect();
        assert_eq!(
            listed,
            [
                ("Bun", "1.3.5".to_owned(), None),
                ("Go", "1.27.0".to_owned(), None),
                ("Java", "openjdk version \"25\"".to_owned(), None),
            ]
        );
        let java = installed(all, false).pop().unwrap();
        assert!(java.problem.is_some_and(|said| said.contains("jiyu trust")));
    }

    #[test]
    fn a_version_is_read_from_either_output_of_a_program_that_succeeds() {
        let version = |script: &str| version_of("sh", &["-c", script]);
        assert_eq!(version("echo 1.2; echo note >&2").as_deref(), Some("1.2"));
        assert_eq!(version("echo 1.2 >&2").as_deref(), Some("1.2"));
        assert_eq!(version("echo 1.2; exit 1"), None);
        assert_eq!(version_of("no-such-program", &[]), None);
    }

    #[test]
    fn bun_needs_1_2_3_and_not_the_early_1_3_releases() {
        assert!(bun_problem("1.2.2").is_some());
        assert!(bun_problem("1.2.3").is_none());
        assert!(bun_problem("1.3.1").is_some());
        assert!(bun_problem("1.3.2").is_none());
        assert!(bun_problem("1.4.2").is_none());
    }

    #[test]
    fn the_go_version_is_the_word_after_go_version() {
        assert_eq!(go_version("go version go1.27.0 darwin/arm64"), "1.27.0");
        assert_eq!(go_version("go version go1.26.7 linux/amd64"), "1.26.7");
        assert_eq!(
            go_version("go version devel go1.28-6c7b0a2 Tue Dec 1 2026 darwin/arm64"),
            "1.28-6c7b0a2"
        );
        assert!(go_problem(go_version("go version go1.27.0 darwin/arm64"), true, false).is_none());
        assert!(go_problem(go_version("go version go1.26.7 darwin/arm64"), true, false).is_some());
    }

    #[test]
    fn old_go_on_macos_needs_the_trust_store() {
        assert!(go_problem("1.26.7", true, false).is_some());
        assert!(go_problem("1.26.7", true, true).is_none());
        assert!(go_problem("1.27rc1", true, false).is_none());
        assert!(go_problem("1.26.7", false, false).is_none());
        assert!(go_reads_only_the_trust_store("1.26.7", true));
        assert!(!go_reads_only_the_trust_store("1.27rc1", true));
        assert!(!go_reads_only_the_trust_store("1.26.7", false));
    }
}

#[cfg(test)]
mod properties {
    use proptest::prelude::*;

    use super::*;

    proptest! {
        #![proptest_config(ProptestConfig { cases: 256, ..ProptestConfig::default() })]

        #[test]
        fn a_version_is_read_as_its_numbers_whatever_follows_them(
            major in any::<u32>(),
            minor in any::<u32>(),
            patch in any::<u32>(),
            suffix in "([a-z-]{1,4}[0-9]{0,2})?",
        ) {
            prop_assert_eq!(parse_version(&format!("{major}.{minor}.{patch}{suffix}")), (major, minor, patch));
        }

        #[test]
        fn any_version_text_is_read_without_panicking(version in "\\PC{0,20}") {
            let _ = parse_version(&version);
            let _ = bun_problem(&version);
        }
    }
}
