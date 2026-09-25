//! Asking the clients an agent uses whether they trust jiyu (ADR 0005).
//!
//! Every other trust line in the report is something jiyu believes: the
//! keychain holds the root, the hook is in `.zshenv`, Bun is new enough.
//! None of that is what an agent meets. On the machine this was written on,
//! `jiyu doctor` said `✓ Trust` while `node -e "fetch('https://…')"` failed
//! with `UNABLE_TO_GET_ISSUER_CERT_LOCALLY` (#155): the keychain was right
//! and irrelevant, because a runtime carrying its own CA list is reached by
//! the variables of ADR 0009 and by nothing the keychain can say.
//!
//! So this asks instead of inferring, which is what ADR 0005 calls for:
//! 接続の結果で判断する. Each client found on `PATH` fetches one jiyu name
//! and the line reports what came back.
//!
//! What is asked, and what is not:
//!
//! - The clients here are the ones ADR 0009 names as reading a CA variable,
//!   plus curl, which `docs/requirements.md` names by hand. They are asked
//!   in parallel and cost one process start each: 56 ms for Bun 1.4.2 and
//!   227 ms for Node 26.9.0 against loopback, so the whole line lands
//!   inside the slowest of them. `jiyu doctor` went from 0.06–0.08 s to
//!   0.18–0.19 s on the machine measured, which is still a command to run
//!   on a whim rather than one behind a flag.
//! - Go and Java are not asked. Neither can fetch a URL without a compile,
//!   which is seconds rather than milliseconds, and both are already on the
//!   report as `SSR runtimes`, which is a statement about versions.
//! - No headless browser is started. Playwright's engines live outside
//!   `PATH` and starting one costs seconds — an order of magnitude more
//!   than this whole report — so the line names them and the steps instead
//!   of launching them (ADR 0005 の帰結, amended).
//!
//! A client is only called untrusted when it said so: an answer jiyu does
//! not recognise is reported as "could not ask", never as a verdict.
//!
//! The clients are started with `.<tld>` in `NO_PROXY`, the same value
//! `jiyu run` gives the command it starts (ADR 0026). Without it, three of
//! them put jiyu's own name on the wire: measured against a listener on
//! loopback standing in for a company proxy, `jiyu doctor` produced
//! `CONNECT jiyu-doctor.localhost:443` from curl, Bun and Python, to
//! whatever host `HTTPS_PROXY` names (#183). These are jiyu's own child
//! processes, so the entry is the interposition ADR 0026 already settled
//! rather than a new one — and a diagnosis that sends the name it is
//! diagnosing off the machine is worse than no diagnosis.
//!
//! What that gives up is measuring the proxy by walking into it, and the
//! answer was never there to begin with. `Surroundings::proxy` is `Some`
//! exactly when this environment names a proxy for jiyu's URLs and its
//! bypass list does not excuse them, which jiyu reads in
//! `ssr::proxy::in_the_way` before any client starts. So the proxy is
//! stated from the environment, whatever the clients answered, and the
//! clients' answers are about trust, which is what this line is for.
//!
//! Reading it is also the only way to get it right. The first version
//! inferred the proxy from a client's connection error, so it fired for a
//! proxy pointed at a closed port and for nothing else: a proxy that
//! answers `403` to the `CONNECT` — what a company proxy does for a host
//! it will not tunnel — matched no wording, and the line fell back to
//! `could not ask curl: curl: (56) CONNECT tunnel failed, response 403`
//! (#183). A predicate over words jiyu does not own cannot hold; the
//! environment jiyu does own can.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use super::{Finding, State};
use crate::ssr;
use crate::ssr::proxy::Proxy;

/// How long one client gets before the report goes on without it. Every
/// client measured answered in under 250 ms against loopback; this is only
/// here so that one that hangs cannot hold the report.
const DEADLINE: Duration = Duration::from_secs(3);

/// `curl`'s exit status for a certificate it would not verify
/// (`CURLE_PEER_FAILED_VERIFICATION`). Its message is matched as well, but
/// the status says it without depending on the wording.
const CURL_CERT_EXIT: i32 = 60;

/// A client an agent reaches for, and the program that makes it fetch a
/// URL and fail loudly if the certificate is refused.
struct Client {
    name: &'static str,
    program: &'static str,
    /// `{url}` in any argument is replaced by the URL to fetch.
    args: &'static [&'static str],
    /// The CA variable that reaches this client (ADR 0009).
    variable: &'static str,
}

/// `fetch` resolves for any status, so only a refused certificate reaches
/// the `catch`; a 404 from a name with no dev server behind it is an answer
/// like any other.
const JS: &str =
    "fetch('{url}').then(()=>{},e=>{console.error((e.cause&&e.cause.code)||e.message);process.exitCode=1})";

/// `urlopen` raises for a 404 as well as for a certificate, so the status
/// error is swallowed and only the certificate one is left to exit with.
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
        args: &["-c", PY],
        variable: "SSL_CERT_FILE",
    },
    Client {
        name: "ruby",
        program: "ruby",
        args: &["-e", RB],
        variable: "SSL_CERT_FILE",
    },
];

/// What one client said when it was asked.
#[derive(Debug, PartialEq, Eq)]
pub enum Reach {
    /// It fetched the URL, so it trusts jiyu.
    Trusted,
    /// It refused the certificate, in its own words.
    Untrusted(String),
    /// Something else stopped the fetch, so this says nothing about trust.
    Unasked(String),
}

#[derive(Debug, PartialEq, Eq)]
pub struct Asked {
    pub client: &'static str,
    /// The CA variable that reaches this client (ADR 0009).
    pub variable: &'static str,
    pub reach: Reach,
}

/// What jiyu already knows about this machine, for the half of the line
/// that says why a client said no.
///
/// Everything here is read once, by the caller, and passed in as a value.
/// The line it feeds is the one part of the report that describes the
/// environment it is running in, so a version of it that reached for that
/// environment itself would be a check nobody can pin down: the first
/// attempt read `SSL_CERT_FILE` inside the formatting and passed on macOS
/// while failing in CI, where Nix sets that variable for every job.
pub struct Surroundings {
    /// Whether the System keychain trusts jiyu's root.
    pub trusted: bool,
    /// Whether the working directory is inside a repository jiyu has given
    /// a URL to, which is where the replacing variables apply (ADR 0009).
    pub in_repo: bool,
    /// The CA variables that are set where the clients were asked, which
    /// is the environment they inherited (`variables_set_here`).
    pub variables_set: Vec<&'static str>,
    /// Whether Playwright's browsers are on this machine.
    pub browsers: bool,
    pub ca_root: PathBuf,
    /// The proxy this environment would send jiyu's names to, if any
    /// (`crate::ssr::proxy::in_the_way`). Read, never reached: the clients
    /// asked above had jiyu's TLD in their bypass list, so this says what a
    /// client started outside jiyu would do, not what one did.
    pub proxy: Option<Proxy>,
    /// jiyu's TLD, for the entry the line tells the reader to add.
    pub tld: &'static str,
}

/// The CA variables set in this process, which every client asked from
/// here inherits. The one place in this module that reads the environment.
pub fn variables_set_here() -> Vec<&'static str> {
    CLIENTS
        .iter()
        .map(|c| c.variable)
        .filter(|v| std::env::var_os(v).is_some())
        .collect()
}

/// Asks every client on `PATH` to fetch `url`, all at once, so the line
/// costs the slowest client rather than the sum of them.
///
/// The clients inherit this process's environment — the CA variables above
/// all, because what the report is for is what the user's own commands
/// meet. `bypass` is the one thing added to it: the bypass list that keeps
/// jiyu's name off the wire, computed once by the caller from this
/// process's own environment (`ssr::proxy::bypass_here`).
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

/// What jiyu tells the clients it starts about the proxy: both spellings of
/// the bypass list, or nothing when jiyu's names already skip it.
///
/// Stated as a value rather than set from inside `ask`, so that what one of
/// these processes is told can be checked without starting one.
fn bypass_env(bypass: Option<&str>) -> Vec<(&'static str, String)> {
    let Some(list) = bypass else {
        return Vec::new();
    };
    ssr::proxy::BYPASS
        .into_iter()
        .map(|name| (name, list.to_owned()))
        .collect()
}

/// `None` when the client is not on `PATH`: a machine without Deno is not
/// a machine with a problem.
async fn ask(client: &'static Client, url: &str, bypass: Option<&str>) -> Option<Asked> {
    let args: Vec<String> = client.args.iter().map(|a| a.replace("{url}", url)).collect();
    let run = tokio::process::Command::new(client.program)
        .args(&args)
        .envs(bypass_env(bypass))
        .stdin(Stdio::null())
        .output();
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

/// What a client's exit status and message amount to.
///
/// The default is "could not ask", not "not trusted": a client that failed
/// for a reason jiyu does not recognise — the daemon went away mid-report,
/// a program invoked in a way a newer release changed — must not be
/// reported as refusing the certificate.
///
/// A proxy is not among the reasons weighed here. It was, and the predicate
/// could only ever be a guess at other people's wording (#183); now the
/// clients are asked past the proxy and the proxy is read from the
/// environment, so this question is the one it was always meant to be:
/// trusted, refused, or no answer jiyu can read.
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

/// The line on which a client said it would not verify the certificate.
///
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

/// Whether Playwright's browsers are on this machine.
///
/// They are not on `PATH` — Playwright keeps them in a cache of its own —
/// so this is the only way to know they are worth a word. The environment
/// is read here and nowhere below, so `browsers_at` can be asked a
/// question with one answer.
pub fn browsers_installed(home: &Path) -> bool {
    let configured = std::env::var_os("PLAYWRIGHT_BROWSERS_PATH").map(PathBuf::from);
    browsers_at(home, configured.as_deref())
}

/// `configured` is `PLAYWRIGHT_BROWSERS_PATH`, which Playwright honours in
/// place of its caches rather than alongside them.
fn browsers_at(home: &Path, configured: Option<&Path>) -> bool {
    match configured {
        Some(dir) => dir.is_dir(),
        None => {
            home.join("Library/Caches/ms-playwright").is_dir() || home.join(".cache/ms-playwright").is_dir()
        }
    }
}

/// Whether `dir` is inside a repository jiyu has given a URL to, which is
/// where the replacing CA variables apply (ADR 0009). The daemon writes
/// that list for the shell hook; this reads the same file.
pub fn inside_a_repo_with_a_url(repos: &Path, dir: &Path) -> bool {
    let Ok(text) = std::fs::read_to_string(repos) else {
        return false;
    };
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .any(|root| dir == Path::new(root) || dir.starts_with(root))
}

/// The line when there is nothing to ask about, because nothing is serving
/// the name. Asking anyway would spend six process starts to rediscover
/// what the first line of the report already says.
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
        lines.push(format!("{} open it without a warning", list(&trusted)));
    }
    if !unasked.is_empty() {
        for a in asked {
            if let Reach::Unasked(said) = &a.reach {
                lines.push(format!("could not ask {}: {said}", a.client));
            }
        }
    }
    if s.browsers {
        lines.push(browsers_line(&s.ca_root));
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
            format!("{} open {url} without a warning", list(&trusted)),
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

/// Clients that refused for the same reason, and the variables behind them.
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

    /// The clients and the variables, as they go into a sentence.
    fn named(&self) -> Option<(String, String)> {
        (!self.clients.is_empty()).then(|| (self.clients.join(", "), self.variables.join(", ")))
    }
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
        lines.push(format!(
            "{vars} is what reaches {clients} (ADR 0009) and nothing set it here; \
             `jiyu run -- <command>` sets it for one command and `eval \"$(jiyu ca-env)\"` for \
             this shell, neither of which touches a startup file"
        ));
    }
    if let Some((clients, vars)) = outside.named() {
        lines.push(format!(
            "jiyu sets {vars} only inside a repository it has given a URL to, and this directory \
             is not one (ADR 0009), so {clients} keep their own CAs here; \
             `jiyu run -- <command>` sets it anywhere"
        ));
    }
    if let Some((clients, vars)) = set_anyway.named() {
        lines.push(format!(
            "{vars} is set and {clients} refused anyway, so the file it points at is not the CA \
             that signed this certificate; `jiyu trust --renew` and a new shell"
        ));
    }
    if !s.trusted {
        lines.push(
            "the System keychain does not trust jiyu's root either, which is the `Trust` line \
             above"
                .to_owned(),
        );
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
fn browsers_line(ca_root: &Path) -> String {
    format!(
        "Playwright's browsers are installed and not asked, because starting one costs seconds: \
         Chromium takes the System keychain, so the `Trust` line answers for it, and Firefox \
         keeps its own NSS database — `certutil -A -n jiyu -t C,, -d sql:<profile> -i {}` puts \
         jiyu's root in one",
        ca_root.display()
    )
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

    /// A machine stated in full, so that none of these tests asks the
    /// machine it is running on anything. `variables_set` empty is the
    /// case a Mac happens to be in and a Nix-built CI runner is not:
    /// reading it from the environment made this suite pass on one and
    /// fail on the other.
    fn surroundings() -> Surroundings {
        Surroundings {
            trusted: true,
            in_repo: false,
            variables_set: Vec::new(),
            browsers: false,
            ca_root: PathBuf::from("/d/ca/root.pem"),
            proxy: None,
            tld: "localhost",
        }
    }

    /// A proxy that answers, which is what a company proxy does and what
    /// the predicate this replaced could not see: the listener the issue
    /// was reproduced against logged the `CONNECT` and replied `403`
    /// (#183).
    fn behind_a_proxy() -> Surroundings {
        Surroundings {
            proxy: Some(Proxy {
                variable: "HTTPS_PROXY",
                address: "http://127.0.0.1:19998".to_owned(),
            }),
            ..surroundings()
        }
    }

    /// The words the runtimes actually print, measured on macOS 27 against
    /// a jiyu name whose CA was not in reach: Node 26.9.0 and Bun 1.4.2
    /// disagree on the wording of the same refusal.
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

    /// An answer jiyu does not recognise must not become a verdict: the
    /// whole point of asking is that the report stops guessing.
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

    /// What jiyu tells the processes it starts, checked without starting
    /// one. Both spellings, never one: a client that read the spelling jiyu
    /// left alone would see a list without jiyu's TLD in it (ADR 0026).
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

    /// The symptom the issue was filed for: `✓ Trust` beside a Node that
    /// cannot open the URL. The line has to name the client, quote what it
    /// said, and give a way out that edits no startup file — the hook is
    /// `SSR trust`'s question, not this one's (#155).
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
        assert!(detail.contains("UNABLE_TO_GET_ISSUER_CERT_LOCALLY"), "{detail}");
        assert!(detail.contains("NODE_EXTRA_CA_CERTS"), "{detail}");
        assert!(detail.contains("jiyu run -- <command>"), "{detail}");
        assert!(detail.contains("curl open it without a warning"), "{detail}");
        // Nothing here tells the user to edit a startup file.
        assert!(!detail.contains(".zshenv"), "{detail}");
    }

    /// Outside a repository jiyu has given a URL to, the replacing
    /// variables are unset on purpose (ADR 0009). That is the design
    /// speaking, so the line says so rather than calling it a defect.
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

    /// The state a company machine is in, and the one the old predicate
    /// could not see: the proxy answered, so every client reached jiyu past
    /// the entry jiyu set for them and none of them failed. The proxy is
    /// still there, and the line names it, the variable, the address and the
    /// entry (#183). The state is a failure whatever the user turned down in
    /// `jiyu init`, because a company's proxy is not something they chose
    /// there.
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
        // The line the report used to fall back to (#183, #172).
        assert!(!detail.contains("could not ask"), "{detail}");
    }

    /// Nothing about the proxy is said on a machine that has none, so the
    /// line the proxy costs is not a line every reader pays.
    #[test]
    fn a_machine_with_no_proxy_hears_nothing_about_one() {
        let asked = [asked("curl", "CURL_CA_BUNDLE", Reach::Trusted)];
        let finding = finding("https://x.localhost", &asked, false, &surroundings());
        assert_eq!(finding.state, State::Ok);
        assert!(!finding.detail.contains("NO_PROXY"), "{}", finding.detail);
        assert!(!finding.detail.contains("proxy"), "{}", finding.detail);
    }

    /// A refused certificate and a swallowed name are different failures
    /// and the head line names both, so neither is hidden behind the
    /// other.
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

    /// Nothing to ask is not the same as a failure, and a report that says
    /// "✗" for a machine with no HTTP client would be wrong about it.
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

    /// A machine where everything works says so in one line, and says which
    /// clients were behind that answer.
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

    /// Turned down in `jiyu init` is the user's choice, not a fault, and
    /// the rest of the report treats it that way.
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

    /// Playwright's browsers are the clients this check will not start, so
    /// the line has to hand over the steps instead — including the one
    /// `--fix` could never take, since Firefox's NSS database lives in a
    /// profile jiyu does not own.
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

    /// `PLAYWRIGHT_BROWSERS_PATH` is stated rather than read, so this says
    /// the same thing on a machine that has it set as on one that does
    /// not.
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

    /// The same list the shell hook reads, read the same way: a directory
    /// counts when it is the root or under it.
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
}
