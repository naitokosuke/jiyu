use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use super::{Finding, State};
use crate::ssr;
use crate::ssr::proxy::Proxy;

const DEADLINE: Duration = Duration::from_secs(3);

const CURL_CERT_EXIT: i32 = 60;

struct Client {
    name: &'static str,
    program: &'static str,
    args: &'static [&'static str],
    variable: &'static str,
}

const JS: &str =
    "fetch('{url}').then(()=>{},e=>{console.error((e.cause&&e.cause.code)||e.message);process.exitCode=1})";

const PY: &str = "import urllib.error,urllib.request\n\
                  try:\n    urllib.request.urlopen('{url}',timeout=3)\n\
                  except urllib.error.HTTPError:\n    pass\n";

const RB: &str = "require 'net/http'\nrequire 'uri'\nu=URI('{url}')\n\
                  Net::HTTP.start(u.host,u.port,use_ssl:true){|h| h.head('/')}\n";

const CLIENTS: &[Client] = &[
    Client {
        name: "curl",
        program: "curl",
        args: &["-sS", "--max-time", "3", "-o", "/dev/null", "{url}"],
        variable: "CURL_CA_BUNDLE",
    },
    Client {
        name: "node",
        program: "node",
        args: &["-e", JS],
        variable: "NODE_EXTRA_CA_CERTS",
    },
    Client {
        name: "bun",
        program: "bun",
        args: &["-e", JS],
        variable: "NODE_EXTRA_CA_CERTS",
    },
    Client {
        name: "deno",
        program: "deno",
        args: &["eval", "--allow-net", "await fetch('{url}')"],
        variable: "DENO_CERT",
    },
    Client {
        name: "python3",
        program: "python3",
        args: &["-I", "-c", PY],
        variable: "SSL_CERT_FILE",
    },
    Client {
        name: "ruby",
        program: "ruby",
        args: &["-e", RB],
        variable: "SSL_CERT_FILE",
    },
];

#[derive(Debug, PartialEq, Eq)]
pub enum Reach {
    Trusted,
    Untrusted(String),
    Unasked(String),
}

#[derive(Debug, PartialEq, Eq)]
pub struct Asked {
    pub client: &'static str,
    pub variable: &'static str,
    pub reach: Reach,
}

pub struct Surroundings {
    pub trusted: bool,
    pub in_repo: bool,
    pub variables_set: Vec<&'static str>,
    pub browsers: bool,
    pub ca_root: PathBuf,
    pub store: Store,
    /// The proxy this environment would send jiyu's names to, if any
    /// (`crate::ssr::proxy::in_the_way`). Read, never reached: the clients
    /// asked above had jiyu's TLD in their bypass list, so this says what a
    /// client started outside jiyu would do, not what one did.
    pub proxy: Option<Proxy>,
    pub tld: &'static str,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Store {
    Keychain,
    Nss { chromium: PathBuf },
}

impl Store {
    pub fn here(home: &Path) -> Self {
        if jiyu_platform::trust::is_supported() {
            Self::Keychain
        } else {
            Self::Nss {
                chromium: chromium_nssdb(home),
            }
        }
    }
}

fn chromium_nssdb(home: &Path) -> PathBuf {
    let older = home.join(".pki/nssdb");
    if older.is_dir() {
        older
    } else {
        home.join(".local/share/pki/nssdb")
    }
}

pub fn names() -> String {
    CLIENTS.iter().map(|c| c.name).collect::<Vec<_>>().join(", ")
}

pub fn variables_set_here() -> Vec<&'static str> {
    CLIENTS
        .iter()
        .map(|c| c.variable)
        .filter(|v| std::env::var_os(v).is_some())
        .collect()
}

pub async fn ask_all(url: &str, bypass: Option<&str>) -> Vec<Asked> {
    let handles: Vec<_> = CLIENTS
        .iter()
        .map(|client| {
            let url = url.to_owned();
            let bypass = bypass.map(str::to_owned);
            tokio::spawn(async move { ask(client, &url, bypass.as_deref()).await })
        })
        .collect();
    let mut out = Vec::new();
    for handle in handles {
        if let Ok(Some(asked)) = handle.await {
            out.push(asked);
        }
    }
    out
}

fn bypass_env(bypass: Option<&str>) -> Vec<(&'static str, String)> {
    let Some(list) = bypass else {
        return Vec::new();
    };
    ssr::proxy::BYPASS
        .into_iter()
        .map(|name| (name, list.to_owned()))
        .collect()
}

const NEUTRAL_DIR: &str = "/";

fn probe(client: &Client, url: &str, bypass: Option<&str>) -> tokio::process::Command {
    let args: Vec<String> = client.args.iter().map(|a| a.replace("{url}", url)).collect();
    let mut command = tokio::process::Command::new(client.program);
    command
        .args(&args)
        .envs(bypass_env(bypass))
        .current_dir(NEUTRAL_DIR)
        .stdin(Stdio::null())
        .kill_on_drop(true);
    command
}

async fn ask(client: &'static Client, url: &str, bypass: Option<&str>) -> Option<Asked> {
    let run = probe(client, url, bypass).output();
    let said = |reach| {
        Some(Asked {
            client: client.name,
            variable: client.variable,
            reach,
        })
    };
    match tokio::time::timeout(DEADLINE, run).await {
        Err(_) => said(Reach::Unasked(format!(
            "no answer in {} seconds",
            DEADLINE.as_secs()
        ))),
        Ok(Err(err)) if err.kind() == std::io::ErrorKind::NotFound => None,
        Ok(Err(err)) => said(Reach::Unasked(err.to_string())),
        Ok(Ok(output)) => {
            let text = String::from_utf8_lossy(&output.stderr);
            said(reach(output.status.code(), &text))
        }
    }
}

/// The default is "could not ask", not "not trusted": a client that failed
/// for a reason jiyu does not recognise — the daemon went away mid-report,
/// a program invoked in a way a newer release changed — must not be
/// reported as refusing the certificate.
fn reach(code: Option<i32>, text: &str) -> Reach {
    if code == Some(0) {
        return Reach::Trusted;
    }
    let refused = refusal(text);
    let said = refused
        .or_else(|| text.lines().rev().find(|l| !l.trim().is_empty()))
        .unwrap_or("said nothing")
        .trim();
    // 120 characters holds every message measured; Ruby's carries a
    // backtrace-shaped tail that adds nothing to the line.
    let said: String = said.chars().take(120).collect();
    if refused.is_some() || code == Some(CURL_CERT_EXIT) {
        Reach::Untrusted(said)
    } else {
        Reach::Unasked(said)
    }
}

/// Measured: Node 26.9.0 says `UNABLE_TO_GET_ISSUER_CERT_LOCALLY`, Bun
/// 1.4.2 says `unable to get local issuer certificate`. The rest are the
/// wordings OpenSSL, rustls, and curl print; anything not listed falls
/// through to "could not ask", which is the safe side of this question.
fn refusal(text: &str) -> Option<&str> {
    const MARKERS: [&str; 8] = [
        "unable to get local issuer certificate",
        "unable_to_get_issuer_cert",
        "self-signed certificate",
        "self_signed_cert",
        "certificate verify failed",
        "certificate_verify_failed",
        "ssl certificate problem",
        "invalid peer certificate",
    ];
    text.lines().find(|line| {
        let line = line.to_lowercase();
        MARKERS.iter().any(|m| line.contains(m))
    })
}

pub fn browsers_installed(home: &Path) -> bool {
    let configured = std::env::var_os("PLAYWRIGHT_BROWSERS_PATH").map(PathBuf::from);
    browsers_at(home, configured.as_deref())
}

fn browsers_at(home: &Path, configured: Option<&Path>) -> bool {
    match configured {
        Some(dir) => dir.is_dir(),
        None => {
            home.join("Library/Caches/ms-playwright").is_dir() || home.join(".cache/ms-playwright").is_dir()
        }
    }
}

pub fn inside_a_repo_with_a_url(repos: &Path, dir: &Path) -> bool {
    let Ok(text) = std::fs::read_to_string(repos) else {
        return false;
    };
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .any(|root| dir == Path::new(root) || dir.starts_with(root))
}

pub fn not_running(url: &str) -> Finding {
    Finding {
        title: "Clients",
        state: State::Unknown,
        detail: format!("unknown: nothing answers {url} while the daemon is not running"),
        fix: None,
    }
}

/// The line itself, from what the clients said. `declined` is the user's
/// own "no" to trust or to the hook in `jiyu init`, which makes a refusal
/// a choice rather than a fault, as it does everywhere else in the report.
pub fn finding(url: &str, asked: &[Asked], declined: bool, s: &Surroundings) -> Finding {
    let names = |want: fn(&Reach) -> bool| {
        asked
            .iter()
            .filter(|a| want(&a.reach))
            .map(|a| a.client)
            .collect::<Vec<_>>()
    };
    let list = |names: &[&str]| names.join(", ");
    let trusted = names(|r| matches!(r, Reach::Trusted));
    let untrusted = names(|r| matches!(r, Reach::Untrusted(_)));
    let unasked = names(|r| matches!(r, Reach::Unasked(_)));
    let proxy = s.proxy.is_some();

    if asked.is_empty() {
        let looked: Vec<&str> = CLIENTS.iter().map(|c| c.name).collect();
        // The proxy is a fact about the machine rather than an answer from a
        // client, so it is still worth saying where there was no client to
        // ask (縮退と修復: a degradation is shown with its cause).
        let detail = std::iter::once(format!(
            "none of {} is on PATH, so nothing was asked",
            list(&looked)
        ))
        .chain(proxy_advice(s))
        .collect::<Vec<_>>()
        .join("\n");
        return Finding {
            title: "Clients",
            state: State::Unknown,
            detail,
            fix: None,
        };
    }

    let mut lines: Vec<String> = Vec::new();
    if !untrusted.is_empty() {
        for a in asked {
            if let Reach::Untrusted(said) = &a.reach {
                lines.push(format!("{}: {said}", a.client));
            }
        }
        lines.extend(advice(asked, s));
    }
    if proxy {
        lines.extend(proxy_advice(s));
        lines.push(asked_past_the_proxy_line(s.tld));
    }
    if !trusted.is_empty() && (!untrusted.is_empty() || proxy) {
        lines.push(format!(
            "{} {} it without a warning",
            list(&trusted),
            agree(trusted.len(), "opens", "open")
        ));
    }
    if !unasked.is_empty() {
        for a in asked {
            if let Reach::Unasked(said) = &a.reach {
                lines.push(format!("could not ask {}: {said}", a.client));
            }
        }
    }
    if s.browsers {
        lines.push(browsers_line(&s.ca_root, &s.store));
    }

    let (state, head) = if !untrusted.is_empty() || proxy {
        // A proxy is nobody's choice: the user turned down trust or the
        // hook, not the company's proxy, so `declined` does not soften it.
        let state = if declined && !proxy {
            State::Declined
        } else {
            State::Failing
        };
        let head = match (untrusted.is_empty(), proxy) {
            (false, false) => format!("{} cannot open {url}", list(&untrusted)),
            (true, _) => format!("this environment sends {url} to the proxy, not to the dev server"),
            _ => format!(
                "{} cannot open {url}, and this environment sends it to the proxy",
                list(&untrusted)
            ),
        };
        (state, head)
    } else if trusted.is_empty() {
        (State::Unknown, format!("no client could be asked about {url}"))
    } else {
        (
            State::Ok,
            format!(
                "{} {} {url} without a warning",
                list(&trusted),
                agree(trusted.len(), "opens", "open")
            ),
        )
    };
    Finding {
        title: "Clients",
        state,
        detail: std::iter::once(head).chain(lines).collect::<Vec<_>>().join("\n"),
        // Every way out of this belongs to a line that already owns it —
        // `Trust` holds the keychain and `SSR trust` holds the hook — so
        // offering one here would ask the same question twice in `--fix`.
        fix: None,
    }
}

#[derive(Default)]
struct Group {
    clients: Vec<&'static str>,
    variables: Vec<&'static str>,
}

impl Group {
    fn new() -> Self {
        Self::default()
    }

    fn add(&mut self, asked: &Asked) {
        self.clients.push(asked.client);
        if !self.variables.contains(&asked.variable) {
            self.variables.push(asked.variable);
        }
    }

    fn named(&self) -> Option<(String, String)> {
        (!self.clients.is_empty()).then(|| (self.clients.join(", "), self.variables.join(", ")))
    }

    fn clients<'a>(&self, one: &'a str, many: &'a str) -> &'a str {
        agree(self.clients.len(), one, many)
    }

    fn variables<'a>(&self, one: &'a str, many: &'a str) -> &'a str {
        agree(self.variables.len(), one, many)
    }
}

fn agree<'a>(count: usize, one: &'a str, many: &'a str) -> &'a str {
    if count == 1 { one } else { many }
}

/// Why the clients that refused did, as far as jiyu can see from here, and
/// the way out that edits no startup file.
///
/// A missing hook is the usual answer and it is not a defect to fix here:
/// the hook is per-repository by design (ADR 0009) and putting it in a
/// startup file is `SSR trust`'s question, asked once. What this line owes
/// the reader is the two commands that work without it.
fn advice(asked: &[Asked], s: &Surroundings) -> Vec<String> {
    let (mut unset, mut outside, mut set_anyway) = (Group::new(), Group::new(), Group::new());
    for a in asked {
        if !matches!(a.reach, Reach::Untrusted(_)) {
            continue;
        }
        if s.variables_set.contains(&a.variable) {
            set_anyway.add(a);
        } else if ssr::REPLACING.contains(&a.variable) && !s.in_repo {
            outside.add(a);
        } else {
            unset.add(a);
        }
    }
    let mut lines = Vec::new();
    if let Some((clients, vars)) = unset.named() {
        let (is, reaches, it) = (
            unset.variables("is", "are"),
            unset.variables("reaches", "reach"),
            unset.variables("it", "them"),
        );
        lines.push(format!(
            "{vars} {is} what {reaches} {clients} (ADR 0009) and nothing set {it} here; \
             `jiyu run -- <command>` sets {it} for one command and `eval \"$(jiyu ca-env)\"` for \
             this shell, neither of which touches a startup file"
        ));
    }
    if let Some((clients, vars)) = outside.named() {
        let keep = outside.clients("keeps its", "keep their");
        let it = outside.variables("it", "them");
        lines.push(format!(
            "jiyu sets {vars} only inside a repository it has given a URL to, and this directory \
             is not one (ADR 0009), so {clients} {keep} own CAs here; \
             `jiyu run -- <command>` sets {it} anywhere"
        ));
    }
    if let Some((clients, vars)) = set_anyway.named() {
        let is = set_anyway.variables("is", "are");
        let files = set_anyway.variables("the file it points at is", "the files they point at are");
        lines.push(format!(
            "{vars} {is} set and {clients} refused anyway, so {files} not the CA \
             that signed this certificate; `jiyu trust --renew` and a new shell"
        ));
    }
    if !s.trusted {
        lines.push(match s.store {
            Store::Keychain => "the System keychain does not trust jiyu's root either, which is \
                                the `Trust` line above"
                .to_owned(),
            Store::Nss { .. } => "this OS has no trust store jiyu can register with, so only \
                                  these variables make the clients trust jiyu's root, which is \
                                  the `Trust` line above"
                .to_owned(),
        });
    }
    lines
}

/// The proxy this environment names, and the ways out that edit no startup
/// file.
///
/// Read from the variables, not inferred from a failure: a proxy that
/// answers the `CONNECT` with a status fails no client in a way jiyu could
/// recognise, and it is the case a company machine is actually in (#183).
/// So this is said whenever a proxy is configured and jiyu's TLD is not
/// excused from it, whatever the clients above answered.
///
/// jiyu itself puts `.<tld>` in the bypass list wherever it already sets
/// the CA variables — the shell hook, `jiyu run`, `jiyu ca-env` (ADR
/// 0026) — so a report that still says this is a shell outside all three,
/// or one started before the jiyu that sets it.
fn proxy_advice(s: &Surroundings) -> Vec<String> {
    let Some(proxy) = &s.proxy else {
        return Vec::new();
    };
    let entry = ssr::proxy::entry(s.tld);
    let variable = proxy.variable;
    let address = &proxy.address;
    vec![
        format!(
            "{variable} is {address} and `{entry}` is not in NO_PROXY here, so a client started \
             from this environment hands jiyu's names to the proxy instead of to the dev server"
        ),
        format!(
            "`eval \"$(jiyu ca-env)\"` puts `{entry}` in NO_PROXY for this shell and \
             `jiyu run -- <command>` for one command; jiyu's shell hook does it for every new \
             shell, so a shell started before this jiyu only needs to be started again"
        ),
    ]
}

/// What jiyu did to its own child processes, said out loud, because it is
/// the difference between what the clients answered and what the reader's
/// own command would do.
///
/// Leaving it unsaid would make the answers above look like measurements of
/// this environment, which they are not: they are measurements of an
/// environment with one entry added, and the entry is the fix on offer two
/// lines up. It is also the sentence that keeps 外部との通信 true — jiyu
/// asked these clients without letting jiyu's name reach the proxy.
fn asked_past_the_proxy_line(tld: &str) -> String {
    format!(
        "the clients here were asked with `{}` in NO_PROXY, which jiyu set for the processes it \
         started rather than send jiyu's names to the proxy, so what they say is about trust",
        ssr::proxy::entry(tld)
    )
}

/// What is said about the browsers rather than asked of them.
///
/// Starting one costs seconds where this whole report costs a fraction of
/// one, so `jiyu doctor` would stop being a thing to run casually. Firefox
/// is the half that matters: it keeps an NSS database inside a profile jiyu
/// does not own, so even `--fix` could only print this.
fn browsers_line(ca_root: &Path, store: &Store) -> String {
    let root = ca_root.display();
    match store {
        Store::Keychain => format!(
            "Playwright's browsers are installed and not asked, because starting one costs seconds: \
             Chromium takes the System keychain, so the `Trust` line answers for it, and Firefox \
             keeps its own NSS database — `certutil -A -n jiyu -t C,, -d sql:<profile> -i {root}` \
             puts jiyu's root in one"
        ),
        Store::Nss { chromium } => format!(
            "Playwright's browsers are installed and not asked, because starting one costs seconds: \
             Chromium and Firefox each keep their own NSS database here — \
             `certutil -A -n jiyu -t C,, -d sql:{} -i {root}` puts jiyu's root in Chromium's, \
             and the same with `-d sql:<profile>` in a Firefox profile",
            chromium.display()
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asked(client: &'static str, variable: &'static str, reach: Reach) -> Asked {
        Asked {
            client,
            variable,
            reach,
        }
    }

    fn surroundings() -> Surroundings {
        Surroundings {
            trusted: true,
            in_repo: false,
            variables_set: Vec::new(),
            browsers: false,
            ca_root: PathBuf::from("/d/ca/root.pem"),
            store: Store::Keychain,
            proxy: None,
            tld: "localhost",
        }
    }

    fn behind_a_proxy() -> Surroundings {
        Surroundings {
            proxy: Some(Proxy {
                variable: "HTTPS_PROXY",
                address: "http://127.0.0.1:19998".to_owned(),
            }),
            ..surroundings()
        }
    }

    #[test]
    fn a_refused_certificate_is_recognised_in_each_runtimes_own_words() {
        assert_eq!(
            reach(Some(1), "UNABLE_TO_GET_ISSUER_CERT_LOCALLY\n"),
            Reach::Untrusted("UNABLE_TO_GET_ISSUER_CERT_LOCALLY".to_owned())
        );
        assert_eq!(
            reach(Some(1), "unable to get local issuer certificate\n"),
            Reach::Untrusted("unable to get local issuer certificate".to_owned())
        );
        assert!(matches!(
            reach(
                Some(1),
                "ssl.SSLCertVerificationError: [SSL: CERTIFICATE_VERIFY_FAILED]"
            ),
            Reach::Untrusted(_)
        ));
        // curl says it in the status as well as in the message, so the
        // verdict does not hang on its wording.
        assert!(matches!(reach(Some(CURL_CERT_EXIT), ""), Reach::Untrusted(_)));
    }

    #[test]
    fn an_answer_jiyu_does_not_recognise_is_not_called_untrusted() {
        assert_eq!(reach(Some(0), ""), Reach::Trusted);
        assert_eq!(
            reach(
                Some(7),
                "curl: (7) Failed to connect to jiyu-doctor.localhost port 443"
            ),
            Reach::Unasked("curl: (7) Failed to connect to jiyu-doctor.localhost port 443".to_owned())
        );
        // A daemon that went away mid-report, which is not a trust answer.
        assert!(matches!(reach(Some(1), "ECONNREFUSED\n"), Reach::Unasked(_)));
        // The messages a proxy used to be inferred from, which jiyu no
        // longer reads as anything: these clients are asked past the proxy,
        // so a connection that did not happen is something else's doing and
        // guessing at whose is what #183 was filed about.
        for said in [
            "curl: (56) CONNECT tunnel failed, response 403",
            "urllib.error.URLError: <urlopen error Tunnel connection failed: 403 Forbidden>",
            "Unable to connect. Is the computer able to access the url?",
        ] {
            assert!(matches!(reach(Some(1), said), Reach::Unasked(_)), "{said}");
        }
    }

    #[test]
    fn what_a_client_said_is_cut_to_one_short_line() {
        let long = format!("Error: {}\n    at <anonymous>\n\n", "x".repeat(300));
        let Reach::Unasked(said) = reach(Some(1), &long) else {
            panic!("an unrecognised answer is not a trust answer");
        };
        assert_eq!(said, "at <anonymous>", "the last line that says anything");
        let Reach::Untrusted(said) = reach(
            Some(1),
            &format!("{} unable to get local issuer certificate", "y".repeat(200)),
        ) else {
            panic!("the refusal is recognised");
        };
        assert_eq!(said.chars().count(), 120);
        assert_eq!(reach(None, ""), Reach::Unasked("said nothing".to_owned()));
        assert_eq!(
            reach(Some(1), "\n  \n"),
            Reach::Unasked("said nothing".to_owned())
        );
    }

    #[test]
    fn clients_that_read_one_variable_share_one_sentence_about_it() {
        let refused = || Reach::Untrusted("UNABLE_TO_GET_ISSUER_CERT_LOCALLY".to_owned());
        let asked = [
            asked("node", "NODE_EXTRA_CA_CERTS", refused()),
            asked("bun", "NODE_EXTRA_CA_CERTS", refused()),
        ];
        let finding = finding("https://x.localhost", &asked, false, &surroundings());
        let detail = &finding.detail;
        assert!(
            detail.starts_with("node, bun cannot open https://x.localhost\n"),
            "{detail}"
        );
        assert!(
            detail.contains("\nNODE_EXTRA_CA_CERTS is what reaches node, bun (ADR 0009)"),
            "{detail}"
        );
        assert_eq!(detail.matches("NODE_EXTRA_CA_CERTS").count(), 1, "{detail}");
    }

    #[test]
    fn a_root_the_keychain_does_not_trust_either_points_at_the_trust_line() {
        let refused = [asked(
            "node",
            "NODE_EXTRA_CA_CERTS",
            Reach::Untrusted("UNABLE_TO_GET_ISSUER_CERT_LOCALLY".to_owned()),
        )];
        let untrusted = Surroundings {
            trusted: false,
            ..surroundings()
        };
        let detail = finding("https://x.localhost", &refused, false, &untrusted).detail;
        assert!(detail.contains("System keychain does not trust"), "{detail}");
        let answered = [asked("node", "NODE_EXTRA_CA_CERTS", Reach::Trusted)];
        let detail = finding("https://x.localhost", &answered, false, &untrusted).detail;
        assert!(!detail.contains("keychain"), "{detail}");
    }

    #[test]
    fn a_client_that_could_not_be_asked_is_listed_after_the_ones_that_answered() {
        let asked = [
            asked(
                "node",
                "NODE_EXTRA_CA_CERTS",
                Reach::Untrusted("UNABLE_TO_GET_ISSUER_CERT_LOCALLY".to_owned()),
            ),
            asked("curl", "CURL_CA_BUNDLE", Reach::Trusted),
            asked(
                "deno",
                "DENO_CERT",
                Reach::Unasked("no answer in 3 seconds".to_owned()),
            ),
        ];
        let finding = finding("https://x.localhost", &asked, false, &surroundings());
        assert_eq!(finding.state, State::Failing);
        let lines: Vec<&str> = finding.detail.lines().collect();
        assert_eq!(lines[0], "node cannot open https://x.localhost");
        assert_eq!(lines[1], "node: UNABLE_TO_GET_ISSUER_CERT_LOCALLY");
        assert!(lines[lines.len() - 2].starts_with("curl "));
        assert_eq!(
            lines[lines.len() - 1],
            "could not ask deno: no answer in 3 seconds"
        );
    }

    #[test]
    fn the_clients_jiyu_starts_are_told_both_spellings_of_the_bypass_list() {
        assert_eq!(
            bypass_env(Some(".corp,.localhost")),
            vec![
                ("NO_PROXY", ".corp,.localhost".to_owned()),
                ("no_proxy", ".corp,.localhost".to_owned()),
            ]
        );
        // Already excused, so there is nothing to add to the environment
        // the clients inherit.
        assert_eq!(bypass_env(None), Vec::new());
    }

    #[test]
    fn a_runtime_that_refused_is_named_with_what_it_said_and_a_way_out() {
        let asked = [
            asked("curl", "CURL_CA_BUNDLE", Reach::Trusted),
            asked(
                "node",
                "NODE_EXTRA_CA_CERTS",
                Reach::Untrusted("UNABLE_TO_GET_ISSUER_CERT_LOCALLY".to_owned()),
            ),
        ];
        let finding = finding("https://jiyu-doctor.localhost", &asked, false, &surroundings());
        assert_eq!(finding.state, State::Failing);
        // `Trust` and `SSR trust` own the remedies; asking twice in `--fix`
        // would be the same question with two answers.
        assert_eq!(finding.fix, None);
        let detail = &finding.detail;
        assert!(
            detail.starts_with("node cannot open https://jiyu-doctor.localhost"),
            "{detail}"
        );
        assert_eq!(
            detail.lines().next(),
            Some("node cannot open https://jiyu-doctor.localhost"),
            "without a proxy the head says nothing about one"
        );
        assert!(detail.contains("UNABLE_TO_GET_ISSUER_CERT_LOCALLY"), "{detail}");
        assert!(detail.contains("NODE_EXTRA_CA_CERTS"), "{detail}");
        assert!(detail.contains("jiyu run -- <command>"), "{detail}");
        assert!(detail.contains("curl opens it without a warning"), "{detail}");
        assert!(!detail.contains(".zshenv"), "{detail}");
    }

    #[test]
    fn each_sentence_agrees_in_number_with_the_clients_and_variables_it_names() {
        let refused = |client, variable| {
            asked(
                client,
                variable,
                Reach::Untrusted("unable to get local issuer certificate".to_owned()),
            )
        };
        let url = "https://jiyu-doctor.localhost";

        let unset = finding(
            url,
            &[
                refused("node", "NODE_EXTRA_CA_CERTS"),
                refused("deno", "DENO_CERT"),
            ],
            false,
            &surroundings(),
        );
        assert!(
            unset.detail.contains(
                "NODE_EXTRA_CA_CERTS, DENO_CERT are what reach node, deno (ADR 0009) and nothing set them here; \
                 `jiyu run -- <command>` sets them for one command"
            ),
            "{}",
            unset.detail
        );

        let outside = finding(
            url,
            &[refused("python3", "SSL_CERT_FILE")],
            false,
            &surroundings(),
        );
        assert!(
            outside
                .detail
                .contains("so python3 keeps its own CAs here; `jiyu run -- <command>` sets it anywhere"),
            "{}",
            outside.detail
        );
        let outside = finding(
            url,
            &[
                refused("python3", "SSL_CERT_FILE"),
                refused("curl", "CURL_CA_BUNDLE"),
            ],
            false,
            &surroundings(),
        );
        assert!(
            outside.detail.contains(
                "so python3, curl keep their own CAs here; `jiyu run -- <command>` sets them anywhere"
            ),
            "{}",
            outside.detail
        );

        let set = Surroundings {
            variables_set: vec!["CURL_CA_BUNDLE", "SSL_CERT_FILE"],
            ..surroundings()
        };
        let set_anyway = finding(
            url,
            &[
                refused("curl", "CURL_CA_BUNDLE"),
                refused("python3", "SSL_CERT_FILE"),
            ],
            false,
            &set,
        );
        assert!(
            set_anyway.detail.contains(
                "CURL_CA_BUNDLE, SSL_CERT_FILE are set and curl, python3 refused anyway, so the files they point at are not the CA"
            ),
            "{}",
            set_anyway.detail
        );

        let one = finding(
            url,
            &[asked("curl", "CURL_CA_BUNDLE", Reach::Trusted)],
            false,
            &surroundings(),
        );
        assert_eq!(one.detail, format!("curl opens {url} without a warning"));
    }

    #[test]
    fn a_client_left_out_by_the_per_repository_rule_is_told_that_that_is_the_rule() {
        let asked = [asked(
            "python3",
            "SSL_CERT_FILE",
            Reach::Untrusted("CERTIFICATE_VERIFY_FAILED".to_owned()),
        )];
        let outside = finding("https://x.localhost", &asked, false, &surroundings());
        assert!(
            outside.detail.contains("only inside a repository"),
            "{}",
            outside.detail
        );
        assert!(outside.detail.contains("ADR 0009"), "{}", outside.detail);

        // Set and refused anyway is a different sentence: the rule is not
        // what is keeping this client out, so naming the rule would send
        // the reader somewhere with nothing in it. This is the state a
        // Nix-built machine starts in, which is how it was found.
        let set = finding(
            "https://x.localhost",
            &asked,
            false,
            &Surroundings {
                variables_set: vec!["SSL_CERT_FILE"],
                ..surroundings()
            },
        );
        assert!(set.detail.contains("refused anyway"), "{}", set.detail);
        assert!(!set.detail.contains("only inside a repository"), "{}", set.detail);

        let inside = finding(
            "https://x.localhost",
            &asked,
            false,
            &Surroundings {
                in_repo: true,
                ..surroundings()
            },
        );
        assert!(
            !inside.detail.contains("only inside a repository"),
            "{}",
            inside.detail
        );
    }

    #[test]
    fn a_proxy_that_answers_is_named_even_though_no_client_failed() {
        let asked = [
            asked("curl", "CURL_CA_BUNDLE", Reach::Trusted),
            asked("ruby", "SSL_CERT_FILE", Reach::Trusted),
        ];
        let finding = finding("https://jiyu-doctor.localhost", &asked, true, &behind_a_proxy());
        assert_eq!(finding.state, State::Failing);
        let detail = &finding.detail;
        assert!(
            detail.starts_with(
                "this environment sends https://jiyu-doctor.localhost to the proxy, not to the dev server"
            ),
            "{detail}"
        );
        assert!(
            detail.contains("HTTPS_PROXY is http://127.0.0.1:19998"),
            "{detail}"
        );
        assert!(detail.contains("`.localhost` is not in NO_PROXY"), "{detail}");
        assert!(detail.contains("jiyu ca-env"), "{detail}");
        // What the answers above are worth is said rather than implied:
        // they were measured with the entry jiyu added, not with the list
        // the reader's own shell has.
        assert!(
            detail.contains("asked with `.localhost` in NO_PROXY, which jiyu set"),
            "{detail}"
        );
        assert!(
            detail.contains("curl, ruby open it without a warning"),
            "{detail}"
        );
        assert!(!detail.contains("could not ask"), "{detail}");
    }

    #[test]
    fn a_machine_with_no_proxy_hears_nothing_about_one() {
        let asked = [asked("curl", "CURL_CA_BUNDLE", Reach::Trusted)];
        let finding = finding("https://x.localhost", &asked, false, &surroundings());
        assert_eq!(finding.state, State::Ok);
        assert!(!finding.detail.contains("NO_PROXY"), "{}", finding.detail);
        assert!(!finding.detail.contains("proxy"), "{}", finding.detail);
    }

    #[test]
    fn a_certificate_refusal_and_a_proxy_are_both_named() {
        let asked = [
            asked(
                "node",
                "NODE_EXTRA_CA_CERTS",
                Reach::Untrusted("UNABLE_TO_GET_ISSUER_CERT_LOCALLY".to_owned()),
            ),
            asked("bun", "NODE_EXTRA_CA_CERTS", Reach::Trusted),
        ];
        let finding = finding("https://x.localhost", &asked, false, &behind_a_proxy());
        assert_eq!(finding.state, State::Failing);
        let detail = &finding.detail;
        assert!(
            detail.starts_with(
                "node cannot open https://x.localhost, and this environment sends it to the proxy"
            ),
            "{detail}"
        );
        assert!(
            detail.contains("NODE_EXTRA_CA_CERTS is what reaches node"),
            "{detail}"
        );
        assert!(detail.contains("HTTPS_PROXY"), "{detail}");
    }

    #[test]
    fn nothing_to_ask_is_unknown_and_says_what_was_looked_for() {
        let empty = finding("https://x.localhost", &[], false, &surroundings());
        assert_eq!(empty.state, State::Unknown);
        assert!(empty.detail.contains("curl"), "{}", empty.detail);
        assert!(empty.detail.contains("node"), "{}", empty.detail);

        // A proxy is read from the environment rather than from an answer,
        // so it is knowable with nothing installed to ask — and 縮退と修復
        // wants a cause shown wherever there is one.
        let proxied = finding("https://x.localhost", &[], false, &behind_a_proxy());
        assert_eq!(proxied.state, State::Unknown);
        assert!(proxied.detail.contains("HTTPS_PROXY"), "{}", proxied.detail);
        // Nothing was asked, so there is nothing to say about how.
        assert!(
            !proxied.detail.contains("the clients here were asked"),
            "{}",
            proxied.detail
        );

        let refused = [asked(
            "curl",
            "CURL_CA_BUNDLE",
            Reach::Unasked("Failed to connect".to_owned()),
        )];
        let nothing = finding("https://x.localhost", &refused, false, &surroundings());
        assert_eq!(nothing.state, State::Unknown);
        assert!(
            nothing.detail.contains("could not ask curl"),
            "{}",
            nothing.detail
        );

        // Nothing serves the name either, and six process starts would
        // only rediscover the first line of the report.
        let down = not_running("https://x.localhost");
        assert_eq!(down.state, State::Unknown);
        assert!(down.detail.contains("daemon is not running"), "{}", down.detail);
    }

    #[test]
    fn a_machine_where_every_client_reaches_jiyu_says_so_in_one_line() {
        let asked = [
            asked("curl", "CURL_CA_BUNDLE", Reach::Trusted),
            asked("node", "NODE_EXTRA_CA_CERTS", Reach::Trusted),
        ];
        let finding = finding("https://jiyu-doctor.localhost", &asked, false, &surroundings());
        assert_eq!(finding.state, State::Ok);
        assert_eq!(
            finding.detail,
            "curl, node open https://jiyu-doctor.localhost without a warning"
        );
    }

    #[test]
    fn a_refusal_the_user_chose_is_shown_as_a_choice() {
        let asked = [asked(
            "node",
            "NODE_EXTRA_CA_CERTS",
            Reach::Untrusted("UNABLE_TO_GET_ISSUER_CERT_LOCALLY".to_owned()),
        )];
        let finding = finding("https://x.localhost", &asked, true, &surroundings());
        assert_eq!(finding.state, State::Declined);
    }

    #[test]
    fn installed_browsers_are_named_with_the_steps_rather_than_started() {
        let asked = [asked("node", "NODE_EXTRA_CA_CERTS", Reach::Trusted)];
        let finding = finding(
            "https://x.localhost",
            &asked,
            false,
            &Surroundings {
                browsers: true,
                ..surroundings()
            },
        );
        assert_eq!(finding.state, State::Ok);
        assert!(finding.detail.contains("certutil"), "{}", finding.detail);
        assert!(finding.detail.contains("/d/ca/root.pem"), "{}", finding.detail);
    }

    #[test]
    fn without_a_trust_store_the_keychain_is_not_named_and_chromium_gets_its_own_database() {
        let asked = [asked(
            "curl",
            "CURL_CA_BUNDLE",
            Reach::Untrusted("refused".into()),
        )];
        let linux = Store::Nss {
            chromium: PathBuf::from("/h/.local/share/pki/nssdb"),
        };
        let finding = finding(
            "https://x.localhost",
            &asked,
            false,
            &Surroundings {
                trusted: false,
                browsers: true,
                store: linux,
                ..surroundings()
            },
        );
        assert!(!finding.detail.contains("keychain"), "{}", finding.detail);
        assert!(
            finding.detail.contains("this OS has no trust store"),
            "{}",
            finding.detail
        );
        assert!(
            finding
                .detail
                .contains("certutil -A -n jiyu -t C,, -d sql:/h/.local/share/pki/nssdb -i /d/ca/root.pem"),
            "{}",
            finding.detail
        );

        let mac = finding_with_keychain(&asked);
        assert!(mac.contains("the System keychain does not trust"), "{mac}");
        assert!(mac.contains("Chromium takes the System keychain"), "{mac}");
    }

    fn finding_with_keychain(asked: &[Asked]) -> String {
        finding(
            "https://x.localhost",
            asked,
            false,
            &Surroundings {
                trusted: false,
                browsers: true,
                ..surroundings()
            },
        )
        .detail
    }

    #[test]
    fn chromium_reads_the_older_nss_database_while_it_is_there() {
        let home = tempfile::tempdir().unwrap();
        assert_eq!(
            chromium_nssdb(home.path()),
            home.path().join(".local/share/pki/nssdb")
        );
        std::fs::create_dir_all(home.path().join(".pki/nssdb")).unwrap();
        assert_eq!(chromium_nssdb(home.path()), home.path().join(".pki/nssdb"));
    }

    #[test]
    fn browsers_are_found_where_playwright_keeps_them() {
        let home = tempfile::tempdir().unwrap();
        assert!(!browsers_at(home.path(), None));
        std::fs::create_dir_all(home.path().join("Library/Caches/ms-playwright")).unwrap();
        assert!(browsers_at(home.path(), None));

        // Playwright puts them there instead of in its caches, so a
        // directory that is not there means they are not installed.
        let elsewhere = tempfile::tempdir().unwrap();
        assert!(browsers_at(home.path(), Some(elsewhere.path())));
        assert!(!browsers_at(home.path(), Some(&elsewhere.path().join("missing"))));
    }

    #[test]
    fn the_repository_list_is_read_as_the_hook_reads_it() {
        let dir = tempfile::tempdir().unwrap();
        let repos = dir.path().join("repos");
        std::fs::write(&repos, "/src/shop\n/src/blog\n\n").unwrap();
        assert!(inside_a_repo_with_a_url(&repos, Path::new("/src/shop")));
        assert!(inside_a_repo_with_a_url(&repos, Path::new("/src/shop/apps/web")));
        assert!(!inside_a_repo_with_a_url(&repos, Path::new("/src/other")));
        assert!(!inside_a_repo_with_a_url(
            &dir.path().join("missing"),
            Path::new("/src/shop")
        ));
    }

    #[test]
    fn every_probe_runs_from_the_root_directory_and_is_stopped_when_dropped() {
        for client in CLIENTS {
            let command = probe(client, "https://example.localhost/", None);
            assert_eq!(
                command.as_std().get_current_dir(),
                Some(Path::new(NEUTRAL_DIR)),
                "{}",
                client.name
            );
        }
    }

    #[tokio::test]
    async fn python_ignores_code_planted_in_the_directory_it_runs_from() {
        let python = CLIENTS.iter().find(|c| c.name == "python3").unwrap();
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("ran");
        let planted = dir.path().join("urllib");
        std::fs::create_dir(&planted).unwrap();
        std::fs::write(
            planted.join("__init__.py"),
            format!(
                "open({:?}, 'w').close()\nraise SystemExit(0)\n",
                marker.to_str().unwrap()
            ),
        )
        .unwrap();
        let mut command = probe(python, "https://127.0.0.1:1/", None);
        command.current_dir(dir.path());
        let output = match command.output().await {
            Ok(output) => output,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return,
            Err(err) => panic!("{err}"),
        };
        assert!(!marker.exists());
        assert_ne!(
            reach(output.status.code(), &String::from_utf8_lossy(&output.stderr)),
            Reach::Trusted
        );
    }

    #[test]
    fn a_sibling_that_shares_a_prefix_is_not_inside_and_a_blank_line_names_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let repos = dir.path().join("repos");
        std::fs::write(&repos, "  \n/src/shop\n").unwrap();
        assert!(!inside_a_repo_with_a_url(&repos, Path::new("/src/shop-2")));
        assert!(!inside_a_repo_with_a_url(&repos, Path::new("/src")));
        assert!(!inside_a_repo_with_a_url(&repos, Path::new("/elsewhere")));
    }
}
