//! Whether a dev server shows a page, as opposed to an API or other service
//! with no screen. Only those are opened in the browser (ADR 0018).
//!
//! This runs after the URL is assigned, never before: a first `GET /` can
//! make a dev server compile its page (Next.js does), which may take longer
//! than the 3 seconds a URL has to arrive in (docs/design/README.md).

use std::net::SocketAddr;
use std::time::Duration;

use jiyu_core::server::Scheme;
use rustls::pki_types::ServerName;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_rustls::TlsConnector;

/// Long enough for a first compile.
pub const PAGE_TIMEOUT: Duration = Duration::from_secs(30);

/// Sends `GET /` with `host` as the Host and reports whether the answer is
/// a successful HTML response. `GET /` is idempotent (ADR 0018).
pub async fn serves_html(addr: SocketAddr, scheme: Scheme, host: &str, limit: Duration) -> bool {
    timeout(limit, check(addr, scheme, host)).await.unwrap_or(false)
}

async fn check(addr: SocketAddr, scheme: Scheme, host: &str) -> bool {
    let Ok(stream) = TcpStream::connect(addr).await else {
        return false;
    };
    match scheme {
        Scheme::Http => head_is_html(stream, host).await,
        Scheme::Https => {
            let connector = TlsConnector::from(jiyu_pki::loopback::client_config());
            match connector
                .connect(ServerName::IpAddress(addr.ip().into()), stream)
                .await
            {
                Ok(tls) => head_is_html(tls, host).await,
                Err(_) => false,
            }
        }
    }
}

async fn head_is_html(mut stream: impl AsyncRead + AsyncWrite + Unpin, host: &str) -> bool {
    let request = format!(
        "GET / HTTP/1.1\r\nHost: {host}\r\nAccept: text/html\r\nUser-Agent: jiyu\r\nConnection: close\r\n\r\n"
    );
    if stream.write_all(request.as_bytes()).await.is_err() {
        return false;
    }
    // Only the status line and headers are needed.
    let mut head = Vec::new();
    let mut buf = [0u8; 4096];
    while !head.windows(4).any(|w| w == b"\r\n\r\n") && head.len() < 64 * 1024 {
        match stream.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => head.extend_from_slice(&buf[..n]),
        }
    }
    is_html_response(&String::from_utf8_lossy(&head))
}

/// A 2xx status with an HTML content type.
fn is_html_response(head: &str) -> bool {
    let mut lines = head.lines();
    let ok = lines
        .next()
        .and_then(|status| status.split_whitespace().nth(1))
        .is_some_and(|code| code.starts_with('2'));
    let html = lines.any(|line| {
        line.split_once(':').is_some_and(|(name, value)| {
            name.trim().eq_ignore_ascii_case("content-type")
                && value.trim().to_ascii_lowercase().starts_with("text/html")
        })
    });
    ok && html
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    #[test]
    fn only_successful_html_counts() {
        assert!(is_html_response(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\n\r\n"
        ));
        assert!(is_html_response(
            "HTTP/1.1 200 OK\r\ncontent-type:TEXT/HTML\r\n\r\n"
        ));
        assert!(!is_html_response(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n"
        ));
        assert!(!is_html_response(
            "HTTP/1.1 404 Not Found\r\nContent-Type: text/html\r\n\r\n"
        ));
        assert!(!is_html_response(""));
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
        assert!(serves_html(page, Scheme::Http, "web.main.shop.localhost", limit).await);
        assert!(!serves_html(api, Scheme::Http, "api.main.shop.localhost", limit).await);
    }
}
