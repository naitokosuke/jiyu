//! Whether there is a page for a person behind a URL, as opposed to an API
//! or another service with no screen. Only the ones with a page are opened
//! in the browser (ADR 0018).
//!
//! The question is what a browser that opened the URL would find, which is
//! not the same as what `GET /` returns. A root that redirects is the shape
//! of every app with a login, and a host check that turns jiyu's name away
//! is the shape jiyu answers with a page of its own; asking only for a
//! `2xx` with HTML missed both, and the second one hid the very page that
//! explains the refusal (#189).
//!
//! This runs after the URL is assigned, never before: a first `GET /` can
//! make a dev server compile its page (Next.js does), which may take longer
//! than the 3 seconds a URL has to arrive in (docs/design/README.md).

use std::net::SocketAddr;
use std::time::Duration;

use jiyu_core::compat;
use jiyu_core::server::Scheme;
use rustls::pki_types::ServerName;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_rustls::TlsConnector;

pub const PAGE_TIMEOUT: Duration = Duration::from_secs(30);

const MAX_HEAD: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    Page,
    NoPage { status: u16 },
    Silent,
}

pub async fn shows_a_page(addr: SocketAddr, scheme: Scheme, host: &str, limit: Duration) -> Answer {
    timeout(limit, check(addr, scheme, host))
        .await
        .unwrap_or(Answer::Silent)
}

async fn check(addr: SocketAddr, scheme: Scheme, host: &str) -> Answer {
    let Ok(stream) = TcpStream::connect(addr).await else {
        return Answer::Silent;
    };
    match scheme {
        Scheme::Http => ask(stream, host).await,
        Scheme::Https => {
            let connector = TlsConnector::from(jiyu_pki::loopback::client_config());
            match connector
                .connect(ServerName::IpAddress(addr.ip().into()), stream)
                .await
            {
                Ok(tls) => ask(tls, host).await,
                Err(_) => Answer::Silent,
            }
        }
    }
}

async fn ask(mut stream: impl AsyncRead + AsyncWrite + Unpin, host: &str) -> Answer {
    let request = format!(
        "GET / HTTP/1.1\r\nHost: {host}\r\nAccept: text/html\r\nUser-Agent: jiyu\r\nConnection: close\r\n\r\n"
    );
    if stream.write_all(request.as_bytes()).await.is_err() {
        return Answer::Silent;
    }
    let mut read = Vec::new();
    let mut buf = [0u8; 4096];
    let mut limit = MAX_HEAD;
    let mut head: Option<(usize, String, u16)> = None;
    loop {
        if head.is_none()
            && let Some(end) = read.windows(4).position(|w| w == b"\r\n\r\n")
        {
            let text = String::from_utf8_lossy(&read[..end]).into_owned();
            let Some(status) = status_of(&text) else {
                return Answer::Silent;
            };
            if (100..200).contains(&status) && status != 101 {
                read.drain(..end + 4);
                continue;
            }
            // The body is read only for a status a host check answers with.
            // Every other answer is decided by the head, so a page of any
            // size costs one read of its first few kilobytes and no more.
            if !compat::could_be_a_rejection(status) {
                return verdict(status, &text, &[]);
            }
            limit = end + 4 + compat::MAX_BODY;
            head = Some((end + 4, text, status));
        }
        if read.len() >= limit {
            break;
        }
        match stream.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => read.extend_from_slice(&buf[..n]),
        }
    }
    match head {
        Some((body, text, status)) => verdict(status, &text, &read[body..read.len().min(limit)]),
        None => Answer::Silent,
    }
}

fn verdict(status: u16, head: &str, body: &[u8]) -> Answer {
    if is_a_page(status, head, body) {
        Answer::Page
    } else {
        Answer::NoPage { status }
    }
}

/// A redirect counts, and is not followed. The `Location` already says the
/// browser lands somewhere, which is the whole question; following it would
/// cost a second request against a dev server that may still be compiling,
/// and `/` → `/login` → `/` is a loop a dev server can answer forever. What
/// it redirects to is the project's own choice — another path, or another
/// host it wants the browser at — and neither is jiyu's to second-guess.
///
/// A host check rejection counts too, and for a different reason: jiyu does
/// not pass it on. The proxy answers that name with the page naming the
/// setting and the diff (`jiyu_proxy::guide::rejected`), so a page is there
/// whatever the dev server thinks of jiyu's name — and it is the one moment
/// the user is looking, because they just started the dev server (#189).
///
/// Otherwise HTML is a page whatever the status says. A `401` is a login
/// asking, and a `500` is the framework's error page, which names the file
/// and the line and is the screen most worth having open. A dev server
/// mid-compile that answers one and recovers has its page at that URL by
/// the time the tab is looked at.
///
/// The exceptions are `404` and a `403` that is not a recognized rejection:
/// there the status says nothing is at `/`, which is what an API without a
/// page answers — Express's default for a route it has not got is a
/// `text/html` `Cannot GET /`, and that is the case ADR 0018 keeps tabs
/// from opening for.
fn is_a_page(status: u16, head: &str, body: &[u8]) -> bool {
    if (300..400).contains(&status) && header(head, "location").is_some_and(|to| !to.is_empty()) {
        return true;
    }
    if compat::detect(status, body).is_some() {
        return true;
    }
    is_html(head) && !matches!(status, 403 | 404)
}

fn status_of(head: &str) -> Option<u16> {
    head.lines().next()?.split_whitespace().nth(1)?.parse().ok()
}

fn header<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    head.lines().skip(1).find_map(|line| {
        let (field, value) = line.split_once(':')?;
        field.trim().eq_ignore_ascii_case(name).then_some(value.trim())
    })
}

fn is_html(head: &str) -> bool {
    header(head, "content-type").is_some_and(|value| value.to_ascii_lowercase().starts_with("text/html"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    async fn answering(reply: &'static [u8]) -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 1024];
            let _ = stream.read(&mut buf).await;
            let _ = stream.write_all(reply).await;
        });
        addr
    }

    #[tokio::test]
    async fn an_interim_answer_before_the_page_is_skipped() {
        let addr = answering(
            b"HTTP/1.1 103 Early Hints\r\nLink: </app.css>; rel=preload; as=style\r\n\r\n\
              HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 2\r\n\r\nhi",
        )
        .await;
        assert_eq!(
            shows_a_page(
                addr,
                Scheme::Http,
                "web.main.shop.localhost",
                Duration::from_secs(2)
            )
            .await,
            Answer::Page
        );

        let addr = answering(
            b"HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 103 Early Hints\r\n\r\n\
              HTTP/1.1 404 Not Found\r\nContent-Type: text/plain\r\nContent-Length: 0\r\n\r\n",
        )
        .await;
        assert_eq!(
            shows_a_page(
                addr,
                Scheme::Http,
                "web.main.shop.localhost",
                Duration::from_secs(2)
            )
            .await,
            Answer::NoPage { status: 404 },
            "the final answer decides, after every interim one"
        );
    }

    #[tokio::test]
    async fn a_switching_protocols_answer_nobody_asked_for_is_final() {
        let addr = answering(b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: h2c\r\n\r\n").await;
        assert_eq!(
            shows_a_page(
                addr,
                Scheme::Http,
                "web.main.shop.localhost",
                Duration::from_secs(2)
            )
            .await,
            Answer::NoPage { status: 101 }
        );
    }

    const VITE_403: &str = "Blocked request. This host (\"web.main.shop.localhost\") is not allowed.\n\
                            To allow this host, add \"web.main.shop.localhost\" to `server.allowedHosts` in vite.config.js.";

    fn verdict_of(head: &str, body: &str) -> Answer {
        let status = status_of(head).expect("a status line");
        verdict(status, head, body.as_bytes())
    }

    #[test]
    fn a_page_is_whatever_a_browser_would_land_on() {
        for status in ["200 OK", "401 Unauthorized", "500 Internal Server Error"] {
            let head = format!("HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8");
            assert_eq!(verdict_of(&head, ""), Answer::Page, "{status}");
        }
        assert_eq!(
            verdict_of("HTTP/1.1 200 OK\r\ncontent-type:TEXT/HTML", ""),
            Answer::Page
        );

        assert_eq!(
            verdict_of("HTTP/1.1 200 OK\r\nContent-Type: application/json", "{}"),
            Answer::NoPage { status: 200 }
        );
        assert_eq!(
            verdict_of(
                "HTTP/1.1 404 Not Found\r\nContent-Type: text/html",
                "<pre>Cannot GET /</pre>"
            ),
            Answer::NoPage { status: 404 }
        );

        assert_eq!(
            verdict_of("HTTP/1.1 302 Found\r\nLocation: /login", ""),
            Answer::Page
        );
        assert_eq!(
            verdict_of(
                "HTTP/1.1 301 Moved Permanently\r\nlocation: https://app.example.test/",
                ""
            ),
            Answer::Page
        );
        assert_eq!(
            verdict_of("HTTP/1.1 302 Found\r\nContent-Length: 0", ""),
            Answer::NoPage { status: 302 }
        );

        assert_eq!(
            verdict_of("HTTP/1.1 403 Forbidden\r\nContent-Type: text/plain", VITE_403),
            Answer::Page
        );
        assert_eq!(
            verdict_of(
                "HTTP/1.1 403 Forbidden\r\nContent-Type: text/html",
                "<h1>Forbidden</h1>"
            ),
            Answer::NoPage { status: 403 }
        );

        assert_eq!(status_of(""), None);
        assert_eq!(status_of("gibberish"), None);
    }

    async fn server(answer: &'static str) -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf).await;
                let _ = stream.write_all(answer.as_bytes()).await;
            }
        });
        addr
    }

    #[tokio::test]
    async fn a_page_is_recognized_and_an_api_is_not() {
        let page = server("HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 2\r\n\r\nhi").await;
        let api =
            server("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{}").await;
        let limit = Duration::from_secs(2);
        assert_eq!(
            shows_a_page(page, Scheme::Http, "web.main.shop.localhost", limit).await,
            Answer::Page
        );
        assert_eq!(
            shows_a_page(api, Scheme::Http, "api.main.shop.localhost", limit).await,
            Answer::NoPage { status: 200 }
        );
    }

    #[tokio::test]
    async fn a_root_that_redirects_and_a_name_turned_away_are_both_opened() {
        let login = server("HTTP/1.1 302 Found\r\nLocation: /login\r\nContent-Length: 0\r\n\r\n").await;
        let turned = server(concat!(
            "HTTP/1.1 403 Forbidden\r\nContent-Type: text/plain\r\n\r\n",
            "Blocked request. This host (\"web.main.shop.localhost\") is not allowed.\n",
            "To allow this host, add \"web.main.shop.localhost\" to `server.allowedHosts` in vite.config.js."
        ))
        .await;
        let limit = Duration::from_secs(2);
        assert_eq!(
            shows_a_page(login, Scheme::Http, "web.main.shop.localhost", limit).await,
            Answer::Page
        );
        assert_eq!(
            shows_a_page(turned, Scheme::Http, "web.main.shop.localhost", limit).await,
            Answer::Page
        );
    }

    async fn server_in_parts(parts: Vec<Vec<u8>>) -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf).await;
                for part in &parts {
                    let _ = stream.write_all(part).await;
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
            }
        });
        addr
    }

    fn turned_away_head() -> Vec<u8> {
        b"HTTP/1.1 403 Forbidden\r\nContent-Type: text/plain\r\n\r\n".to_vec()
    }

    #[tokio::test]
    async fn a_head_longer_than_one_read_is_read_to_its_end() {
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nSet-Cookie: session={}\r\nContent-Length: 2\r\n\r\nhi",
            "a".repeat(16 * 1024)
        );
        let page = server_in_parts(vec![head.into_bytes()]).await;
        assert_eq!(
            shows_a_page(
                page,
                Scheme::Http,
                "web.main.shop.localhost",
                Duration::from_secs(5)
            )
            .await,
            Answer::Page
        );
    }

    #[tokio::test]
    async fn a_rejection_named_at_the_very_end_of_the_cap_is_recognized() {
        let needle = b"server.allowedHosts";
        let mut body = vec![b'x'; compat::MAX_BODY - needle.len()];
        body.extend_from_slice(needle);
        let (first, last) = body.split_at(compat::MAX_BODY - 8);
        let turned =
            server_in_parts(vec![[turned_away_head(), first.to_vec()].concat(), last.to_vec()]).await;
        assert_eq!(
            shows_a_page(
                turned,
                Scheme::Http,
                "web.main.shop.localhost",
                Duration::from_secs(5)
            )
            .await,
            Answer::Page
        );
    }

    #[tokio::test]
    async fn nothing_past_the_cap_is_read_to_recognize_a_rejection() {
        let turned = server_in_parts(vec![
            [turned_away_head(), vec![b'x'; compat::MAX_BODY]].concat(),
            b"server.allowedHosts".to_vec(),
        ])
        .await;
        assert_eq!(
            shows_a_page(
                turned,
                Scheme::Http,
                "web.main.shop.localhost",
                Duration::from_secs(5)
            )
            .await,
            Answer::NoPage { status: 403 }
        );
    }

    #[tokio::test]
    async fn nothing_past_the_cap_is_judged_even_when_it_arrives_in_the_same_read() {
        let turned = server_in_parts(vec![
            [
                turned_away_head(),
                vec![b'x'; compat::MAX_BODY],
                b"server.allowedHosts".to_vec(),
            ]
            .concat(),
        ])
        .await;
        assert_eq!(
            shows_a_page(
                turned,
                Scheme::Http,
                "web.main.shop.localhost",
                Duration::from_secs(5)
            )
            .await,
            Answer::NoPage { status: 403 }
        );
    }

    #[tokio::test]
    async fn a_service_that_does_not_speak_http_is_silence() {
        let babble = server("+PONG\r\n").await;
        let limit = Duration::from_secs(2);
        assert_eq!(
            shows_a_page(babble, Scheme::Http, "cache.main.shop.localhost", limit).await,
            Answer::Silent
        );
    }

    #[tokio::test]
    async fn a_status_line_without_a_number_is_silence() {
        let garbled = server("HTTP/1.1 OK\r\nContent-Type: text/html\r\n\r\nhi").await;
        let limit = Duration::from_secs(2);
        assert_eq!(
            shows_a_page(garbled, Scheme::Http, "web.main.shop.localhost", limit).await,
            Answer::Silent
        );
    }

    #[tokio::test]
    async fn a_port_nothing_listens_on_is_silence() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        let limit = Duration::from_secs(2);
        assert_eq!(
            shows_a_page(addr, Scheme::Http, "web.main.shop.localhost", limit).await,
            Answer::Silent
        );
    }

    #[tokio::test]
    async fn a_server_that_does_not_speak_tls_is_silence_over_https() {
        let plain = server("HTTP/1.1 200 OK\r\nContent-Type: text/html\r\n\r\nhi").await;
        let limit = Duration::from_secs(2);
        assert_eq!(
            shows_a_page(plain, Scheme::Https, "web.main.shop.localhost", limit).await,
            Answer::Silent
        );
    }

    #[tokio::test]
    async fn a_rejection_whose_body_never_ends_is_judged_on_what_arrived() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 1024];
            let _ = stream.read(&mut buf).await;
            let _ = stream
                .write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Type: text/html\r\n\r\n")
                .await;
            let filler = vec![b'x'; compat::MAX_BODY + 4096];
            let _ = stream.write_all(&filler).await;
            std::future::pending::<()>().await;
        });
        assert_eq!(
            shows_a_page(
                addr,
                Scheme::Http,
                "web.main.shop.localhost",
                Duration::from_secs(5)
            )
            .await,
            Answer::NoPage { status: 403 }
        );
    }
}

#[cfg(test)]
mod properties {
    use std::fmt::Write as _;

    use proptest::prelude::*;

    use super::*;

    fn fields() -> impl Strategy<Value = Vec<(String, String)>> {
        prop::collection::vec(("[A-Za-z-]{1,14}", "[!-~]([ -~]{0,18}[!-~])?"), 0..6)
    }

    fn head(status: u16, fields: &[(String, String)]) -> String {
        let mut head = format!("HTTP/1.1 {status} Whatever");
        for (name, value) in fields {
            let _ = write!(head, "\r\n{name}:  {value} ");
        }
        head
    }

    proptest! {
        #![proptest_config(ProptestConfig { cases: 256, ..ProptestConfig::default() })]

        #[test]
        fn a_header_is_read_by_its_name_in_any_case(
            status in any::<u16>(),
            fields in fields(),
            wanted in "[A-Za-z-]{1,14}",
        ) {
            let head = head(status, &fields);
            prop_assert_eq!(status_of(&head), Some(status));
            let first = fields
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case(&wanted))
                .map(|(_, value)| value.as_str());
            prop_assert_eq!(header(&head, &wanted.to_ascii_uppercase()), first);
        }

        #[test]
        fn a_redirect_somewhere_is_a_page_and_a_404_never_is(
            status in 300u16..400,
            fields in fields(),
            location in "[!-~]{1,20}",
            body in prop::collection::vec(any::<u8>(), 0..64),
        ) {
            let mut redirect = vec![("Location".to_owned(), location)];
            redirect.extend(fields.iter().cloned());
            prop_assert_eq!(verdict(status, &head(status, &redirect), &body), Answer::Page);
            prop_assert_eq!(verdict(404, &head(404, &fields), &body), Answer::NoPage { status: 404 });
        }

        #[test]
        fn any_answer_is_judged_without_panicking(
            head in "(\\PC|\\r\\n){0,80}",
            body in prop::collection::vec(any::<u8>(), 0..64),
        ) {
            if let Some(status) = status_of(&head) {
                let _ = verdict(status, &head, &body);
            }
        }
    }
}
