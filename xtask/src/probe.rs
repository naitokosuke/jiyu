//! `cargo xtask probe`: the extension features through a real browser, an
//! API and an auth provider jiyu does not control (#276).
//!
//! The integration tests drive jiyu with a Rust HTTP client. What they
//! cannot show is that Chrome sends what the conversion expects, keeps the
//! cookie jiyu rewrote, follows the provider back through the reserved
//! port, and trusts the interception certificate it was handed. Two steps
//! of that are a person's by design: only someone at a terminal approves a
//! project config (`jiyu setup`), and the dedicated browser opens on their
//! screen. So this is run by the user, once, in their own terminal.
//!
//! It builds a throwaway repository with two worktrees, serves a fake API
//! (which takes only the unified origin and sets a cookie for `localhost`)
//! and a fake auth provider from this process, starts a dev server per
//! worktree under `jiyu run`, asks the user to approve, and opens both
//! worktrees in `jiyu browser`. Each page calls the API, reads its cookie
//! back, calls `https://httpbin.org/anything` through interception and logs
//! in. What every side received is written to one file, and read back into
//! a line per requirement.

use std::collections::{BTreeSet, HashMap};
use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// The origin the fake API and the fake provider were registered with.
const UNIFIED: &str = "http://localhost:3000";
/// Its callback, as the dev server puts it in the login URL.
const CALLBACK_ENCODED: &str = "http%3A%2F%2Flocalhost%3A3000%2Fcallback";
/// A deployed API that echoes the headers it got, reached through
/// interception in the dedicated browser.
const DEPLOYED: &str = "httpbin.org";
const WORKTREES: [&str; 2] = ["main", "fix"];

pub(crate) fn probe() -> ExitCode {
    match run() {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(err) => {
            eprintln!("probe: {err}");
            ExitCode::FAILURE
        }
    }
}

/// `probe-dev <port> <worktree> <events> <auth port>`: the dev server one
/// worktree runs under `jiyu run`.
pub(crate) fn dev(args: &[String]) -> ExitCode {
    let [port, worktree, events, auth] = args else {
        eprintln!("usage: probe-dev <port> <worktree> <events> <auth port>");
        return ExitCode::FAILURE;
    };
    let Ok(listener) = TcpListener::bind(format!("127.0.0.1:{port}")) else {
        eprintln!("probe-dev: cannot listen on 127.0.0.1:{port}");
        return ExitCode::FAILURE;
    };
    let (worktree, events, auth) = (worktree.clone(), PathBuf::from(events), auth.clone());
    serve(&listener, move |request| {
        dev_answer(&request, &worktree, &events, &auth)
    });
    ExitCode::SUCCESS
}

fn run() -> Result<bool, String> {
    let installed = jiyu().arg("--version").output();
    if !installed.is_ok_and(|out| out.status.success()) {
        return Err("no jiyu to run: put it on PATH, or name it with JIYU=/path/to/jiyu".into());
    }
    if TcpListener::bind("127.0.0.1:3000").is_err() {
        println!(
            "! Port 3000 is in use. If another project's unified origin holds it, this probe's cannot, and the login check fails."
        );
    }
    let keychains = certificates();

    // The same place every run, so the worktrees keep their URLs; a run cut
    // short leaves it behind for the next to clear.
    let dir = std::env::temp_dir().join("jiyu-probe");
    let _ = std::fs::remove_dir_all(&dir);
    let main = dir.join("jiyu-probe");
    let fix = dir.join("jiyu-probe-fix");
    let events = dir.join("events.log");
    std::fs::create_dir_all(&main).map_err(|e| format!("cannot create {}: {e}", main.display()))?;

    // Ports that stay the same from run to run keep the jiyu.toml the same,
    // so an approval made once stands for the next run.
    let api = (8800..8900)
        .find_map(|port| TcpListener::bind(("127.0.0.1", port)).ok())
        .ok_or("no free port between 8800 and 8899")?;
    let auth = (8800..8900)
        .find_map(|port| TcpListener::bind(("127.0.0.1", port)).ok())
        .ok_or("no free port between 8800 and 8899")?;
    let api_port = api.local_addr().map_err(|e| e.to_string())?.port();
    let auth_port = auth.local_addr().map_err(|e| e.to_string())?.port();
    repository(&main, &fix, api_port)?;
    {
        let events = events.clone();
        thread::spawn(move || serve(&api, move |request| api_answer(&request, &events)));
    }
    {
        let events = events.clone();
        thread::spawn(move || serve(&auth, move |request| auth_answer(&request, &events)));
    }

    let mut servers = Vec::new();
    let mut urls = Vec::new();
    let mut opened = false;
    let outcome = (|| {
        // Each starts looking past the port the one before took: that one
        // may not have bound it yet, so it still looks free.
        let mut from = 8700;
        for (worktree, place) in WORKTREES.iter().zip([&main, &fix]) {
            let (server, port) = start_dev(place, worktree, &events, auth_port, from)?;
            servers.push(server);
            from = port + 1;
        }
        println!("Waiting for jiyu to give both worktrees a URL…");
        println!("jiyu may also open them in your everyday browser, where the pages do nothing.");
        for place in [&main, &fix] {
            urls.push(url_of(place)?);
        }
        for url in &urls {
            println!("  {url}");
        }

        println!();
        println!("jiyu now asks you to approve the probe's jiyu.toml. Answer y to run the checks.");
        let approved = jiyu().arg("setup").current_dir(&main).status();
        if !approved.is_ok_and(|status| status.success()) {
            return Err("not approved, so there is nothing to check".to_owned());
        }
        // The daemon reads approvals and configs again every few seconds.
        thread::sleep(Duration::from_secs(5));

        println!();
        println!("Opening both worktrees in `jiyu browser`. The pages log in by themselves; leave them be.");
        for url in &urls {
            let launched = jiyu().args(["browser", &format!("{url}/?run")]).status();
            if !launched.is_ok_and(|status| status.success()) {
                return Err(format!("`jiyu browser {url}` failed"));
            }
            opened = true;
            // The second launch hands its URL to the first, which has to
            // hold the profile by then.
            thread::sleep(Duration::from_secs(3));
        }
        wait_for_logins(&events);
        Ok(())
    })();

    for server in &mut servers {
        let _ = server.kill();
        let _ = server.wait();
    }
    let result = outcome.map(|()| {
        let seen = read_events(&events);
        let mut passed = report(&seen);
        let unchanged = certificates() == keychains;
        passed &= line(
            unchanged,
            "The keychains hold no certificate they did not hold before",
            "a certificate was added while the probe ran",
        );
        passed
    });
    let _ = std::fs::remove_dir_all(&dir);
    println!();
    println!("Removed the probe's repository.");
    if opened {
        println!("The dedicated browser stays open; close it when done.");
    }
    println!(
        "Its two URLs stay in `jiyu ls --all` as stopped, and its approval stays on record; neither does anything."
    );
    result
}

/// The jiyu that `JIYU` names, or the one on PATH. A binary built from a
/// checkout is often on neither path a shell looks in.
fn jiyu() -> Command {
    Command::new(std::env::var_os("JIYU").unwrap_or_else(|| "jiyu".into()))
}

fn repository(main: &Path, fix: &Path, api_port: u16) -> Result<(), String> {
    let config = format!(
        "intercept = [\"{DEPLOYED}\"]\n\
         \n\
         [forward]\n\
         \"/api\" = \"http://127.0.0.1:{api_port}\"\n\
         \n\
         [unified_origin]\n\
         origin = \"{UNIFIED}\"\n\
         route = \"path\"\n\
         paths = [\"/api\"]\n\
         callbacks = [\"/callback\"]\n\
         \n\
         [rewrite.\"{DEPLOYED}\"]\n\
         origin = \"{UNIFIED}\"\n"
    );
    std::fs::write(main.join("jiyu.toml"), config).map_err(|e| e.to_string())?;
    let git = |args: &[&str]| -> Result<(), String> {
        let status = Command::new("git")
            .args([
                "-c",
                "user.name=jiyu probe",
                "-c",
                "user.email=probe@localhost",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .current_dir(main)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|e| e.to_string())?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("git {} failed", args.join(" ")))
        }
    };
    git(&["init", "-b", "main"])?;
    git(&["add", "jiyu.toml"])?;
    git(&["commit", "-m", "probe"])?;
    git(&["worktree", "add", "-b", "fix", &fix.display().to_string()])
}

fn start_dev(
    place: &Path,
    worktree: &str,
    events: &Path,
    auth_port: u16,
    from: u16,
) -> Result<(Child, u16), String> {
    let port = (from..8800)
        .find(|port| TcpListener::bind(("127.0.0.1", *port)).is_ok())
        .ok_or("no free port below 8800")?;
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    jiyu()
        .arg("run")
        .arg("--")
        .arg(me)
        .args([
            "probe-dev",
            &port.to_string(),
            worktree,
            &events.display().to_string(),
            &auth_port.to_string(),
        ])
        .current_dir(place)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|server| (server, port))
        .map_err(|e| format!("cannot start the dev server: {e}"))
}

fn url_of(place: &Path) -> Result<String, String> {
    let deadline = Instant::now() + Duration::from_mins(1);
    while Instant::now() < deadline {
        if let Ok(out) = jiyu().arg("url").current_dir(place).output()
            && out.status.success()
        {
            let url = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            if url.starts_with("https://") {
                return Ok(url);
            }
        }
        thread::sleep(Duration::from_millis(500));
    }
    Err(format!(
        "{} got no URL within a minute; `jiyu ls --all` says why",
        place.display()
    ))
}

fn wait_for_logins(events: &Path) {
    let deadline = Instant::now() + Duration::from_mins(2);
    while Instant::now() < deadline {
        let seen = read_events(events);
        if WORKTREES
            .iter()
            .all(|worktree| find(&seen, "callback", worktree).is_some())
        {
            return;
        }
        thread::sleep(Duration::from_millis(500));
    }
    println!("! Not every page came back from the login within two minutes.");
}

/// A line per requirement and worktree, and whether all of them held.
fn report(seen: &[HashMap<String, String>]) -> bool {
    let mut passed = true;
    for worktree in WORKTREES {
        println!();
        println!("{worktree}:");
        let session = find(seen, "session", worktree);
        let origin = session
            .and_then(|e| e.get("origin"))
            .map_or("nothing", String::as_str);
        passed &= line(
            origin == UNIFIED,
            &format!("The API got Origin {UNIFIED}"),
            &format!("the API got Origin {origin}"),
        );
        let referer = session
            .and_then(|e| e.get("referer"))
            .map_or("nothing", String::as_str);
        passed &= line(
            referer.starts_with(&format!("{UNIFIED}/")),
            &format!("The API got a Referer under {UNIFIED}: {referer}"),
            &format!("the API got Referer {referer}"),
        );
        let cookie = find(seen, "me", worktree)
            .and_then(|e| e.get("cookie"))
            .map_or("nothing", String::as_str);
        passed &= line(
            cookie == format!("probe={worktree}"),
            "The cookie the API set for localhost came back from this worktree only",
            &format!("the API got Cookie {cookie}"),
        );
        let deployed = find(seen, "report", worktree)
            .and_then(|e| e.get("seen"))
            .map_or("nothing", String::as_str);
        passed &= line(
            deployed == UNIFIED,
            &format!("{DEPLOYED}, intercepted, got Origin {UNIFIED} and the page read its answer"),
            &format!("{DEPLOYED} through interception: {deployed}"),
        );
        let state = find(seen, "callback", worktree)
            .and_then(|e| e.get("state"))
            .map_or("nothing", String::as_str);
        passed &= line(
            state.starts_with(&format!("{worktree}-")),
            "The provider's answer to the unified origin came back to the worktree that logged in",
            &format!("this worktree's callback got state {state}"),
        );
    }
    let (logins, lost) = logins(seen);
    println!();
    passed &= line(
        !logins.is_empty() && lost.is_empty(),
        &format!(
            "Each of the {} logins the provider answered came back to the worktree that started it",
            logins.len()
        ),
        &format!("these logins did not come back to the worktree that started them: {lost:?}"),
    );
    for stray in of(seen, "stray").filter_map(|e| e.get("line")) {
        println!("  · The provider also got a request that is no login: {stray}");
    }
    passed
}

fn of<'a>(
    seen: &'a [HashMap<String, String>],
    event: &'static str,
) -> impl Iterator<Item = &'a HashMap<String, String>> {
    seen.iter()
        .filter(move |e| e.get("event").is_some_and(|v| v == event))
}

/// The states of the logins the provider answered, and those of them that
/// did not come back to the worktree that started them. A worktree's
/// login carries its name before the `-`.
fn logins(seen: &[HashMap<String, String>]) -> (Vec<&str>, Vec<&str>) {
    let logins: Vec<&str> = of(seen, "authorize")
        .filter_map(|e| e.get("state"))
        .map(String::as_str)
        .collect();
    let lost = logins
        .iter()
        .copied()
        .filter(|state| {
            let started_by = state.split('-').next().unwrap_or_default();
            !of(seen, "callback").any(|e| {
                e.get("state").is_some_and(|s| s == state)
                    && e.get("worktree").is_some_and(|w| w == started_by)
            })
        })
        .collect();
    (logins, lost)
}

fn line(ok: bool, pass: &str, fail: &str) -> bool {
    if ok {
        println!("  ✓ {pass}");
    } else {
        println!("  ✗ {fail}");
    }
    ok
}

/// What the default keychains hold, by fingerprint.
fn certificates() -> BTreeSet<String> {
    let Ok(out) = Command::new("security")
        .args(["find-certificate", "-a", "-Z"])
        .output()
    else {
        return BTreeSet::new();
    };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| l.starts_with("SHA-1 hash:"))
        .map(str::to_owned)
        .collect()
}

fn dev_answer(request: &Request, worktree: &str, events: &Path, auth: &str) -> Response {
    match (request.method.as_str(), request.path()) {
        ("POST", "/report") => {
            let body = String::from_utf8_lossy(&request.body).into_owned();
            record(
                events,
                &[("event", "report"), ("worktree", worktree), ("seen", &body)],
            );
            Response::ok("text/plain", String::new())
        }
        (_, "/login") => {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos());
            let state = format!("{worktree}-{nanos}");
            Response::redirect(format!(
                "http://127.0.0.1:{auth}/authorize?response_type=code&redirect_uri={CALLBACK_ENCODED}&state={state}"
            ))
        }
        (_, "/callback") => {
            let state = request.param("state").unwrap_or_default();
            record(
                events,
                &[("event", "callback"), ("worktree", worktree), ("state", &state)],
            );
            Response::ok(
                "text/html",
                format!(
                    "<!doctype html><title>jiyu probe {worktree}</title><p>Logged in to {worktree}. The probe has what it needs; this tab can be closed."
                ),
            )
        }
        _ => Response::ok("text/html", page(worktree)),
    }
}

fn page(worktree: &str) -> String {
    format!(
        r"<!doctype html><meta charset=utf-8><title>jiyu probe {worktree}</title>
<p id=s>Calling the API…</p>
<script>
(async () => {{
  // jiyu opens a new URL in the everyday browser too; only the page the
  // probe opened in `jiyu browser` runs the checks.
  if (new URLSearchParams(location.search).get('run') === null) {{
    document.getElementById('s').textContent = 'cargo xtask probe runs this page in jiyu browser; nothing happens here.';
    return;
  }}
  await fetch('/api/session?worktree={worktree}', {{method: 'POST'}}).catch(() => {{}});
  await fetch('/api/me?worktree={worktree}').catch(() => {{}});
  let seen;
  try {{
    const answer = await fetch('https://{DEPLOYED}/anything?worktree={worktree}');
    seen = (await answer.json()).headers.Origin || 'no Origin';
  }} catch (e) {{
    seen = 'the page could not read it: ' + e;
  }}
  await fetch('/report', {{method: 'POST', body: seen}});
  document.getElementById('s').textContent = 'Logging in…';
  location.href = '/login';
}})();
</script>"
    )
}

fn api_answer(request: &Request, events: &Path) -> Response {
    let worktree = request.param("worktree").unwrap_or_default();
    match request.path() {
        "/session" => {
            let origin = request.header("origin").unwrap_or("none");
            let referer = request.header("referer").unwrap_or("none");
            record(
                events,
                &[
                    ("event", "session"),
                    ("worktree", &worktree),
                    ("origin", origin),
                    ("referer", referer),
                ],
            );
            if origin != UNIFIED {
                return Response::status(
                    "403 Forbidden",
                    vec![("Access-Control-Allow-Origin", UNIFIED.to_owned())],
                );
            }
            let mut answer = Response::ok("text/plain", "ok".to_owned());
            answer.headers.push((
                "Set-Cookie",
                format!("probe={worktree}; Domain=localhost; Path=/; HttpOnly; SameSite=Lax"),
            ));
            answer
        }
        "/me" => {
            let cookie = request.header("cookie").unwrap_or("none");
            record(
                events,
                &[("event", "me"), ("worktree", &worktree), ("cookie", cookie)],
            );
            Response::ok("text/plain", cookie.to_owned())
        }
        _ => Response::status("404 Not Found", Vec::new()),
    }
}

fn auth_answer(request: &Request, events: &Path) -> Response {
    if request.path() != "/authorize" {
        let first = format!("{} {}", request.method, request.target);
        record(events, &[("event", "stray"), ("line", &first)]);
        return Response::status("404 Not Found", Vec::new());
    }
    let redirect = request.param("redirect_uri").unwrap_or_default();
    let state = request.param("state").unwrap_or_default();
    record(
        events,
        &[
            ("event", "authorize"),
            ("redirect_uri", &redirect),
            ("state", &state),
        ],
    );
    if redirect != format!("{UNIFIED}/callback") {
        return Response::status("400 Bad Request", Vec::new());
    }
    Response::redirect(format!("{redirect}?code=probe&state={state}"))
}

/// Appends one event as tab-separated `key=value` fields. Every process
/// appends to the same file, each event in one write.
fn record(events: &Path, fields: &[(&str, &str)]) {
    let mut line = fields
        .iter()
        .map(|(key, value)| format!("{key}={}", value.replace(['\t', '\n', '\r'], " ")))
        .collect::<Vec<_>>()
        .join("\t");
    line.push('\n');
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(events) {
        let _ = file.write_all(line.as_bytes());
    }
}

fn read_events(events: &Path) -> Vec<HashMap<String, String>> {
    std::fs::read_to_string(events)
        .unwrap_or_default()
        .lines()
        .map(|line| {
            line.split('\t')
                .filter_map(|field| field.split_once('='))
                .map(|(key, value)| (key.to_owned(), value.to_owned()))
                .collect()
        })
        .collect()
}

/// The last event of a kind from a worktree.
fn find<'a>(
    seen: &'a [HashMap<String, String>],
    event: &str,
    worktree: &str,
) -> Option<&'a HashMap<String, String>> {
    seen.iter().rev().find(|e| {
        e.get("event").is_some_and(|v| v == event) && e.get("worktree").is_some_and(|v| v == worktree)
    })
}

struct Request {
    method: String,
    target: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Request {
    fn read(stream: &TcpStream) -> Option<Self> {
        let mut reader = BufReader::new(stream);
        let mut first = String::new();
        reader.read_line(&mut first).ok()?;
        let mut parts = first.split_whitespace();
        let method = parts.next()?.to_owned();
        let target = parts.next()?.to_owned();
        let mut headers = Vec::new();
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).ok()? == 0 {
                break;
            }
            let line = line.trim_end();
            if line.is_empty() {
                break;
            }
            if let Some((name, value)) = line.split_once(':') {
                headers.push((name.trim().to_ascii_lowercase(), value.trim().to_owned()));
            }
        }
        let length = headers
            .iter()
            .find(|(name, _)| name == "content-length")
            .and_then(|(_, value)| value.parse().ok())
            .unwrap_or(0);
        let mut body = vec![0; length];
        reader.read_exact(&mut body).ok()?;
        Some(Self {
            method,
            target,
            headers,
            body,
        })
    }

    fn path(&self) -> &str {
        self.target.split('?').next().unwrap_or_default()
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, value)| value.as_str())
    }

    fn param(&self, name: &str) -> Option<String> {
        let (_, query) = self.target.split_once('?')?;
        query
            .split('&')
            .filter_map(|pair| pair.split_once('='))
            .find(|(key, _)| *key == name)
            .map(|(_, value)| decode(value))
    }
}

fn decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let escaped = (bytes[i] == b'%')
            .then(|| value.get(i + 1..i + 3))
            .flatten()
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        if let Some(byte) = escaped {
            out.push(byte);
            i += 3;
        } else {
            out.push(if bytes[i] == b'+' { b' ' } else { bytes[i] });
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

struct Response {
    status: &'static str,
    headers: Vec<(&'static str, String)>,
    body: String,
}

impl Response {
    fn ok(content_type: &str, body: String) -> Self {
        Self {
            status: "200 OK",
            headers: vec![("Content-Type", content_type.to_owned())],
            body,
        }
    }

    fn redirect(location: String) -> Self {
        Self {
            status: "302 Found",
            headers: vec![("Location", location)],
            body: String::new(),
        }
    }

    fn status(status: &'static str, headers: Vec<(&'static str, String)>) -> Self {
        Self {
            status,
            headers,
            body: String::new(),
        }
    }

    fn write(&self, mut stream: &TcpStream) {
        let mut head = format!(
            "HTTP/1.1 {}\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\n",
            self.status,
            self.body.len()
        );
        for (name, value) in &self.headers {
            head.push_str(name);
            head.push_str(": ");
            head.push_str(value);
            head.push_str("\r\n");
        }
        head.push_str("\r\n");
        head.push_str(&self.body);
        let _ = stream.write_all(head.as_bytes());
    }
}

fn serve(listener: &TcpListener, answer: impl Fn(Request) -> Response + Send + Sync + 'static) {
    let answer = std::sync::Arc::new(answer);
    for stream in listener.incoming().flatten() {
        let answer = answer.clone();
        thread::spawn(move || {
            if let Some(request) = Request::read(&stream) {
                answer(request).write(&stream);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_the_callback_the_dev_server_sends() {
        assert_eq!(decode(CALLBACK_ENCODED), format!("{UNIFIED}/callback"));
        assert_eq!(decode("a+b%2"), "a b%2");
    }

    #[test]
    fn a_login_counts_as_back_only_at_the_worktree_that_started_it() {
        let event = |fields: &[(&str, &str)]| -> HashMap<String, String> {
            fields
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect()
        };
        let seen = vec![
            event(&[("event", "authorize"), ("state", "main-1")]),
            event(&[("event", "authorize"), ("state", "fix-2")]),
            event(&[("event", "stray"), ("line", "GET /favicon.ico")]),
            event(&[("event", "callback"), ("worktree", "main"), ("state", "main-1")]),
            event(&[("event", "callback"), ("worktree", "main"), ("state", "fix-2")]),
        ];
        assert_eq!(logins(&seen), (vec!["main-1", "fix-2"], vec!["fix-2"]));
    }

    fn everything_held() -> Vec<HashMap<String, String>> {
        let event = |fields: &[(&str, &str)]| -> HashMap<String, String> {
            fields
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect()
        };
        let mut seen = Vec::new();
        for worktree in WORKTREES {
            let state = format!("{worktree}-1");
            let cookie = format!("probe={worktree}");
            seen.extend([
                event(&[
                    ("event", "session"),
                    ("worktree", worktree),
                    ("origin", UNIFIED),
                    ("referer", &format!("{UNIFIED}/")),
                ]),
                event(&[("event", "me"), ("worktree", worktree), ("cookie", &cookie)]),
                event(&[("event", "report"), ("worktree", worktree), ("seen", UNIFIED)]),
                event(&[("event", "authorize"), ("state", &state)]),
                event(&[("event", "callback"), ("worktree", worktree), ("state", &state)]),
            ]);
        }
        seen
    }

    #[test]
    fn the_probe_passes_only_when_every_requirement_held_in_every_worktree() {
        assert!(report(&everything_held()));
        assert!(!report(&[]));
        let broken: [(&str, &str, &str); 5] = [
            ("session", "origin", "https://fix.jiyu-probe.localhost"),
            ("session", "referer", "https://fix.jiyu-probe.localhost/"),
            ("me", "cookie", "probe=main"),
            ("report", "seen", "nothing"),
            ("callback", "state", "main-1"),
        ];
        for (kind, field, value) in broken {
            let mut seen = everything_held();
            let event = seen
                .iter_mut()
                .find(|e| e["event"] == kind && e.get("worktree").is_some_and(|w| w == "fix"))
                .unwrap();
            event.insert(field.to_owned(), value.to_owned());
            assert!(!report(&seen), "{kind} {field} {value}");
        }
    }

    #[test]
    fn events_read_back_as_written() {
        let dir = std::env::temp_dir().join(format!("jiyu-probe-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let events = dir.join("events.log");
        record(
            &events,
            &[
                ("event", "me"),
                ("worktree", "main"),
                ("cookie", "probe=main;\tx"),
            ],
        );
        let seen = read_events(&events);
        assert_eq!(
            find(&seen, "me", "main")
                .and_then(|e| e.get("cookie"))
                .map(String::as_str),
            Some("probe=main; x")
        );
        assert!(find(&seen, "me", "fix").is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

#[cfg(test)]
mod servers {
    use super::*;

    fn ask(
        listener: TcpListener,
        answer: impl Fn(Request) -> Response + Send + Sync + 'static,
        request: &str,
    ) -> String {
        let addr = listener.local_addr().unwrap();
        thread::spawn(move || serve(&listener, answer));
        let mut stream = TcpStream::connect(addr).unwrap();
        stream.write_all(request.as_bytes()).unwrap();
        let mut out = String::new();
        stream.read_to_string(&mut out).unwrap();
        out
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("jiyu-probe-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("events.log")
    }

    #[test]
    fn the_api_takes_only_the_unified_origin_and_sets_a_localhost_cookie() {
        let events = scratch("api");
        let (e1, e2) = (events.clone(), events.clone());
        let taken = ask(
            TcpListener::bind("127.0.0.1:0").unwrap(),
            move |r| api_answer(&r, &e1),
            "POST /session?worktree=main HTTP/1.1\r\nHost: x\r\nOrigin: http://localhost:3000\r\nReferer: http://localhost:3000/\r\nContent-Length: 0\r\n\r\n",
        );
        assert!(taken.starts_with("HTTP/1.1 200"), "{taken}");
        assert!(
            taken.contains("Set-Cookie: probe=main; Domain=localhost"),
            "{taken}"
        );
        let refused = ask(
            TcpListener::bind("127.0.0.1:0").unwrap(),
            move |r| api_answer(&r, &e2),
            "POST /session?worktree=fix HTTP/1.1\r\nHost: x\r\nOrigin: https://fix.jiyu-probe.localhost\r\n\r\n",
        );
        assert!(refused.starts_with("HTTP/1.1 403"), "{refused}");
        let seen = read_events(&events);
        assert_eq!(find(&seen, "session", "main").unwrap()["origin"], UNIFIED);
        assert_eq!(
            find(&seen, "session", "fix").unwrap()["origin"],
            "https://fix.jiyu-probe.localhost"
        );
        std::fs::remove_dir_all(events.parent().unwrap()).unwrap();
    }

    #[test]
    fn the_login_goes_to_the_provider_and_back_to_the_unified_origin() {
        let events = scratch("login");
        let (e1, e2) = (events.clone(), events.clone());
        let login = ask(
            TcpListener::bind("127.0.0.1:0").unwrap(),
            move |r| dev_answer(&r, "main", &e1, "9"),
            "GET /login HTTP/1.1\r\nHost: x\r\n\r\n",
        );
        let location = login
            .lines()
            .find_map(|l| l.strip_prefix("Location: "))
            .unwrap()
            .to_owned();
        let target = location.strip_prefix("http://127.0.0.1:9").unwrap();
        let back = ask(
            TcpListener::bind("127.0.0.1:0").unwrap(),
            move |r| auth_answer(&r, &e2),
            &format!("GET {target} HTTP/1.1\r\nHost: x\r\n\r\n"),
        );
        let back = back.lines().find_map(|l| l.strip_prefix("Location: ")).unwrap();
        assert!(
            back.starts_with("http://localhost:3000/callback?code=probe&state=main-"),
            "{back}"
        );
        std::fs::remove_dir_all(events.parent().unwrap()).unwrap();
    }
}
