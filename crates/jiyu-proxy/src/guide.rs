//! The guide page: what the browser gets for a name whose dev server is
//! stopped, still starting, or not assigned at all.
//!
//! The page listens on `/__jiyu/events` on its own origin and reloads as
//! soon as the dev server answers, instead of polling on a fixed interval,
//! which would add up to one interval to the 3-second target.

use std::convert::Infallible;
use std::fmt::Write as _;
use std::time::Duration;

use http_body_util::BodyExt;
use hyper::body::{Bytes, Frame};
use hyper::header::{self, HeaderMap, HeaderValue};
use hyper::{Response, StatusCode};

use crate::forward::{Body, full, header_text};
use crate::routes::SharedRoutes;

/// Path prefix jiyu answers on every name. Apps rarely use paths starting
/// with `__jiyu`, so the collision is accepted (docs/design/README.md).
pub const RESERVED_PREFIX: &str = "/__jiyu/";
pub const EVENTS_PATH: &str = "/__jiyu/events";

/// How often an idle event stream sends a comment, so proxies and the
/// browser keep the connection open.
const KEEP_ALIVE: Duration = Duration::from_secs(15);

const PROBE_EVERY: Duration = Duration::from_millis(500);

const PROBE_WITHIN: Duration = Duration::from_millis(400);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Situation {
    Stopped,
    NotAnswering,
    AnsweredBadly,
    Unassigned,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Waiting {
    pub after: Option<u64>,
    pub probe: bool,
}

impl Waiting {
    pub fn from_query(query: Option<&str>) -> Self {
        let mut waiting = Waiting::default();
        for pair in query.unwrap_or_default().split('&') {
            match pair.split_once('=') {
                Some(("after", n)) => waiting.after = n.parse().ok(),
                Some(("probe", "1")) => waiting.probe = true,
                _ => {}
            }
        }
        waiting
    }

    fn query(self) -> String {
        match (self.after, self.probe) {
            (None, _) => String::new(),
            (Some(n), false) => format!("?after={n}"),
            (Some(n), true) => format!("?after={n}&probe=1"),
        }
    }
}

/// Whether the request is a page navigation, the only kind that gets the
/// guide page (`jiyu_core::proxy::is_navigation`).
pub fn is_navigation(headers: &HeaderMap) -> bool {
    jiyu_core::proxy::is_navigation(
        header_text(headers, "sec-fetch-mode"),
        header_text(headers, header::ACCEPT),
    )
}

/// Whether a request to the reserved path came from another site. The page
/// itself is same-origin; nothing else has a reason to read these.
pub fn is_cross_site(headers: &HeaderMap) -> bool {
    headers
        .get("sec-fetch-site")
        .is_some_and(|site| site == "cross-site")
}

pub fn page(host: &str, situation: Situation, running: &[String], version: u64) -> Response<Body> {
    let waiting = match situation {
        Situation::Stopped | Situation::Unassigned => Waiting::default(),
        Situation::NotAnswering => Waiting {
            after: Some(version),
            probe: true,
        },
        Situation::AnsweredBadly => Waiting {
            after: Some(version),
            probe: false,
        },
    };
    let (status, title, detail) = match situation {
        Situation::Stopped => (
            StatusCode::SERVICE_UNAVAILABLE,
            "The dev server is not running",
            "This page reloads by itself when it starts again.",
        ),
        Situation::NotAnswering => (
            StatusCode::SERVICE_UNAVAILABLE,
            "The dev server is not answering",
            "It may be restarting. This page reloads by itself when it answers.",
        ),
        Situation::AnsweredBadly => (
            StatusCode::BAD_GATEWAY,
            "The dev server's answer could not be read",
            "It answered with something that is not HTTP, or closed the connection before answering. This page reloads by itself when the dev server restarts.",
        ),
        Situation::Unassigned => (
            StatusCode::NOT_FOUND,
            "No dev server has this name",
            "Start a dev server in the worktree this name belongs to, and this page reloads by itself.",
        ),
    };
    let html = fill(
        TEMPLATE,
        &[
            ("{style}", STYLE),
            ("{title}", title),
            ("{host}", &escape(host)),
            ("{detail}", detail),
            ("{list}", &list_of(running)),
            ("{events}", &format!("{EVENTS_PATH}{}", waiting.query())),
        ],
    );

    let mut res = Response::new(full(html));
    *res.status_mut() = status;
    let headers = res.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert("x-frame-options", HeaderValue::from_static("DENY"));
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; connect-src 'self'; frame-ancestors 'none'",
        ),
    );
    res
}

/// What the browser gets on a port held for a project's unified origin
/// (ADR 0008). Nothing is served there: the number exists so that no dev
/// server takes it, and the page says where the worktrees are instead.
///
/// `200`, not an error: the user opened a URL an API's allow-list told
/// them to, and reached what jiyu meant them to reach.
pub fn reserved_port(port: u16, project: &str, running: &[String]) -> Response<Body> {
    let html = fill(
        RESERVED_TEMPLATE,
        &[
            ("{style}", STYLE),
            ("{port}", &port.to_string()),
            ("{project}", &escape(project)),
            ("{list}", &list_of(running)),
        ],
    );
    let mut res = Response::new(full(html));
    let headers = res.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert("x-frame-options", HeaderValue::from_static("DENY"));
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("default-src 'none'; style-src 'unsafe-inline'; frame-ancestors 'none'"),
    );
    res
}

/// What the browser gets for an auth provider's answer that cannot be told
/// apart: the worktrees it could be for, each link carrying the path and
/// query the provider sent (ADR 0020).
pub fn choose_worktree(port: u16, urls: &[String], posted: Option<&[(String, String)]>) -> Response<Body> {
    let list = if urls.is_empty() {
        "<p class=\"none\">No dev servers are running.</p>".to_owned()
    } else {
        let items = urls.iter().fold(String::new(), |mut items, url| {
            let host = jiyu_core::proxy::origin_host(url).unwrap_or_default();
            let _ = match posted {
                Some(fields) => write!(
                    items,
                    "<li><form method=\"post\" action=\"{}\">{}<button type=\"submit\">{}</button></form></li>",
                    escape(url),
                    hidden_inputs(fields),
                    escape(&host)
                ),
                None => write!(
                    items,
                    "<li><a href=\"{}\">{}</a></li>",
                    escape(url),
                    escape(&host)
                ),
            };
            items
        });
        format!("<ul>{items}</ul>")
    };
    let html = fill(
        CHOOSE_TEMPLATE,
        &[
            ("{style}", STYLE),
            ("{port}", &port.to_string()),
            ("{list}", &list),
        ],
    );
    let mut res = Response::new(full(html));
    let headers = res.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert("x-frame-options", HeaderValue::from_static("DENY"));
    headers.insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("default-src 'none'; style-src 'unsafe-inline'; frame-ancestors 'none'"),
    );
    res
}

fn hidden_inputs(fields: &[(String, String)]) -> String {
    fields.iter().fold(String::new(), |mut inputs, (name, value)| {
        let _ = write!(
            inputs,
            "<input type=\"hidden\" name=\"{}\" value=\"{}\">",
            escape(name),
            escape(value)
        );
        inputs
    })
}

fn list_of(running: &[String]) -> String {
    if running.is_empty() {
        return "<p class=\"none\">No dev servers are running.</p>".to_owned();
    }
    let items = running.iter().fold(String::new(), |mut items, h| {
        let h = escape(h);
        let _ = write!(items, "<li><a href=\"https://{h}/\">https://{h}</a></li>");
        items
    });
    format!("<ul>{items}</ul>")
}

/// The page shown instead of a dev server's host check rejection: which
/// setting turned the name away, and the change that lets it through.
pub fn rejected(host: &str, rejection: crate::compat::Rejection) -> Response<Body> {
    let mut res = Response::new(full(rejected_html(host, rejection)));
    *res.status_mut() = StatusCode::FORBIDDEN;
    let headers = res.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert("x-frame-options", HeaderValue::from_static("DENY"));
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("default-src 'none'; style-src 'unsafe-inline'; frame-ancestors 'none'"),
    );
    res
}

pub fn events(routes: SharedRoutes, host: String, waiting: Waiting) -> Response<Body> {
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Frame<Bytes>, Infallible>>(4);
    tokio::spawn(async move {
        let mut changes = routes.subscribe();
        let mut keep_alive = tokio::time::interval_at(tokio::time::Instant::now() + KEEP_ALIVE, KEEP_ALIVE);
        let mut probe = tokio::time::interval(PROBE_EVERY);
        loop {
            if ready(&routes, &host, waiting).await {
                let _ = tx
                    .send(Ok(Frame::data(Bytes::from_static(b"event: ready\ndata: \n\n"))))
                    .await;
                return;
            }
            tokio::select! {
                changed = changes.changed() => if changed.is_err() { return },
                _ = probe.tick(), if waiting.probe => {}
                _ = keep_alive.tick() => {
                    if tx.send(Ok(Frame::data(Bytes::from_static(b": waiting\n\n")))).await.is_err() {
                        return;
                    }
                }
                () = tx.closed() => return,
            }
        }
    });
    let mut res = Response::new(ChannelBody(rx).map_err(|never| match never {}).boxed());
    let headers = res.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

async fn ready(routes: &SharedRoutes, host: &str, waiting: Waiting) -> bool {
    let Some((upstream, _)) = routes.load().running(host) else {
        return false;
    };
    match waiting.after {
        None => true,
        Some(after) if routes.version() > after => true,
        Some(_) => {
            waiting.probe
                && tokio::time::timeout(PROBE_WITHIN, tokio::net::TcpStream::connect(upstream.addr))
                    .await
                    .is_ok_and(|connected| connected.is_ok())
        }
    }
}

pub fn text(status: StatusCode, body: &str) -> Response<Body> {
    let mut res = Response::new(full(body.to_owned()));
    *res.status_mut() = status;
    res.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    res
}

fn fill(template: &str, values: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(at) = rest.find('{') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        if let Some((placeholder, value)) = values
            .iter()
            .find(|(placeholder, _)| rest.starts_with(placeholder))
        {
            out.push_str(value);
            rest = &rest[placeholder.len()..];
        } else {
            out.push('{');
            rest = &rest[1..];
        }
    }
    out.push_str(rest);
    out
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

struct ChannelBody(tokio::sync::mpsc::Receiver<Result<Frame<Bytes>, Infallible>>);

impl hyper::body::Body for ChannelBody {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        self.0.poll_recv(cx)
    }
}

const TEMPLATE: &str = r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>{title} · jiyu</title>
<style>{style}</style>
</head>
<body>
<main>
<h1>{title}</h1>
<p class="host">{host}</p>
<p class="status"><span class="dot"></span>{detail}</p>
<h2>Running now</h2>
{list}
</main>
<script>
new EventSource("{events}").addEventListener("ready", () => location.reload());
</script>
</body>
</html>
"#;

const RESERVED_TEMPLATE: &str = r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Port {port} is held for {project} · jiyu</title>
<style>{style}</style>
</head>
<body>
<main>
<h1>Nothing serves this port</h1>
<p class="host">http://localhost:{port}</p>
<p>jiyu holds it so that no dev server takes it: it is the origin <code>{project}</code> presents to its API, and a dev server answering here would take the browser off jiyu's path.</p>
<h2>Running now</h2>
{list}
</main>
</body>
</html>
"#;

const CHOOSE_TEMPLATE: &str = r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Which worktree is logging in? · jiyu</title>
<style>{style}</style>
</head>
<body>
<main>
<h1>Which worktree is logging in?</h1>
<p class="host">http://localhost:{port}</p>
<p>The sign-in came back to the unified origin, and jiyu cannot tell which worktree started it. Pick the one you were logging in to:</p>
{list}
</main>
</body>
</html>
"#;

fn rejected_html(host: &str, rejection: crate::compat::Rejection) -> String {
    fill(
        REJECTED_TEMPLATE,
        &[
            ("{style}", STYLE),
            ("{framework}", rejection.framework),
            ("{host}", &escape(host)),
            ("{file}", &escape(rejection.file)),
            ("{entry}", &escape(&rejection.entry_for(host))),
            ("{diff}", &escape(&rejection.diff_for(host))),
        ],
    )
}

const REJECTED_TEMPLATE: &str = r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>{framework} turned this name away · jiyu</title>
<style>{style}</style>
</head>
<body>
<main>
<h1>{framework} turned this name away</h1>
<p class="host">{host}</p>
<p>{framework} checks the Host header against a list of allowed names, and this project's list does not include jiyu's names.
Add <code>{entry}</code> to it in <code>{file}</code>, then reload:</p>
<pre>{diff}</pre>
<p class="none">jiyu does not edit your project; this is the change to make.</p>
</main>
</body>
</html>
"#;

const STYLE: &str = r#"
:root { color-scheme: light dark; --fg: #1d1d1f; --muted: #6e6e73; --bg: #fbfbfd; --line: #d2d2d7; --accent: #0066cc; }
@media (prefers-color-scheme: dark) { :root { --fg: #f5f5f7; --muted: #a1a1a6; --bg: #1d1d1f; --line: #424245; --accent: #2997ff; } }
body { margin: 0; min-height: 100vh; display: grid; place-items: center; background: var(--bg); color: var(--fg);
  font: 15px/1.5 -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif; }
main { max-width: 36rem; padding: 2rem 1.5rem; }
h1 { font-size: 1.4rem; margin: 0 0 .25rem; }
.host { font-family: ui-monospace, SFMono-Regular, Menlo, monospace; color: var(--muted); margin: 0 0 1rem; word-break: break-all; }
.status { display: flex; align-items: center; gap: .5rem; }
.dot { width: .6rem; height: .6rem; border-radius: 50%; background: var(--muted); animation: pulse 1.6s ease-in-out infinite; }
@keyframes pulse { 50% { opacity: .3; } }
h2 { font-size: .8rem; text-transform: uppercase; letter-spacing: .06em; color: var(--muted); margin: 2rem 0 .5rem; border-top: 1px solid var(--line); padding-top: 1rem; }
ul { list-style: none; margin: 0; padding: 0; }
li { margin: .25rem 0; }
a { color: var(--accent); font-family: ui-monospace, SFMono-Regular, Menlo, monospace; text-decoration: none; word-break: break-all; }
a:hover { text-decoration: underline; }
button { font: inherit; font-family: ui-monospace, SFMono-Regular, Menlo, monospace; color: var(--accent); background: none; border: 0; padding: 0; cursor: pointer; word-break: break-all; text-align: left; }
button:hover { text-decoration: underline; }
.none { color: var(--muted); }
code, pre { font-family: ui-monospace, SFMono-Regular, Menlo, monospace; }
pre { background: color-mix(in srgb, var(--line) 35%, transparent); padding: .75rem 1rem; border-radius: .5rem; overflow-x: auto; }
"#;

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        pairs
            .iter()
            .map(|(k, v)| (header::HeaderName::from_static(k), HeaderValue::from_static(v)))
            .collect()
    }

    #[test]
    fn the_events_query_says_what_the_page_waits_for() {
        assert_eq!(Waiting::from_query(None), Waiting::default());
        assert_eq!(
            Waiting::from_query(Some("after=7&probe=1")),
            Waiting {
                after: Some(7),
                probe: true
            }
        );
        assert_eq!(
            Waiting::from_query(Some("after=7")),
            Waiting {
                after: Some(7),
                probe: false
            }
        );
        assert_eq!(
            Waiting::from_query(Some("after=x&probe=0&other")),
            Waiting::default()
        );
        for waiting in [
            Waiting::default(),
            Waiting {
                after: Some(3),
                probe: false,
            },
            Waiting {
                after: Some(3),
                probe: true,
            },
        ] {
            let query = waiting.query();
            assert_eq!(Waiting::from_query(query.strip_prefix('?')), waiting, "{query}");
        }
    }

    #[test]
    fn only_page_navigations_get_the_page() {
        assert!(is_navigation(&headers(&[("sec-fetch-mode", "navigate")])));
        assert!(!is_navigation(&headers(&[("sec-fetch-mode", "cors")])));
        assert!(!is_navigation(&headers(&[
            ("sec-fetch-mode", "no-cors"),
            ("accept", "text/html")
        ])));
        assert!(is_navigation(&headers(&[(
            "accept",
            "text/html,application/xhtml+xml"
        )])));
        assert!(!is_navigation(&headers(&[("accept", "application/json")])));
    }

    async fn html(res: Response<Body>) -> String {
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        String::from_utf8(bytes.to_vec()).unwrap()
    }

    #[tokio::test]
    async fn a_name_that_spells_a_placeholder_is_shown_as_it_was_asked_for() {
        let running = ["web.main.shop.localhost".to_owned()];
        for host in ["{list}.localhost", "{detail}.localhost", "{events}.localhost"] {
            let page = html(page(host, Situation::Unassigned, &running, 0)).await;
            assert!(
                page.contains(&format!("<p class=\"host\">{host}</p>")),
                "{host}: {page}"
            );
        }

        let page = html(reserved_port(3000, "{list}", &running)).await;
        assert!(page.contains("<code>{list}</code>"), "{page}");

        let vite = crate::compat::detect(403, b"server.allowedHosts").expect("Vite's rejection");
        let page = html(rejected("{diff}.localhost", vite)).await;
        assert!(page.contains("<p class=\"host\">{diff}.localhost</p>"), "{page}");
    }

    #[tokio::test]
    async fn host_names_are_escaped() {
        let res = page(
            "<x>.localhost",
            Situation::Unassigned,
            &["a\"b.localhost".into()],
            0,
        );
        assert_eq!(res.status(), StatusCode::NOT_FOUND);
        assert_eq!(res.headers()["x-frame-options"], "DENY");
        assert!(
            res.headers()[header::CONTENT_SECURITY_POLICY]
                .to_str()
                .unwrap()
                .contains("frame-ancestors 'none'")
        );
        let page = html(res).await;
        assert!(
            page.contains("<p class=\"host\">&lt;x&gt;.localhost</p>"),
            "{page}"
        );
        assert!(page.contains("href=\"https://a&quot;b.localhost/\""), "{page}");
        assert!(!page.contains("<x>"), "{page}");
    }

    #[test]
    fn the_rejection_page_names_the_entry_its_diff_adds() {
        for rejection in jiyu_core::compat::KNOWN {
            for host in ["main.shop.localhost", "main.shop.test"] {
                let html = rejected_html(host, rejection);
                let entry = escape(&rejection.entry_for(host));
                assert!(
                    html.contains(&format!("Add <code>{entry}</code> to it")),
                    "{} for {host}: {html}",
                    rejection.framework
                );
                assert!(
                    escape(&rejection.diff_for(host)).contains(&entry),
                    "{} for {host}",
                    rejection.framework
                );
            }
        }
        let rails = jiyu_core::compat::by_framework("Rails").unwrap();
        let html = rejected_html("main.shop.localhost", rails);
        assert!(!html.contains("Add <code>.localhost</code>"), "{html}");
    }
}
