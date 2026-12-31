use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use rustls::pki_types::ServerName;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_rustls::TlsConnector;

use jiyu_core::probe::{Answer as Learned, NotHttp};
pub use jiyu_core::server::Scheme;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Classification {
    Web(Scheme),
    SpeaksFirst,
    NotHttp,
    Unresponsive,
    Closed,
    Refused,
}

impl Classification {
    pub fn answer(self) -> Learned {
        match self {
            Classification::Web(scheme) => Learned::Http(scheme),
            Classification::SpeaksFirst => Learned::NotHttp(NotHttp::SpeaksFirst),
            Classification::NotHttp => Learned::NotHttp(NotHttp::Answered),
            Classification::Unresponsive | Classification::Closed | Classification::Refused => {
                Learned::Unknown
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Timeouts {
    pub greeting: Duration,
    pub answer: Duration,
    pub handshake_after_400: Duration,
}

impl Default for Timeouts {
    fn default() -> Self {
        Self {
            greeting: Duration::from_millis(150),
            answer: Duration::from_secs(1),
            handshake_after_400: Duration::from_millis(250),
        }
    }
}

const PROBE_REQUEST: &[u8] = b"HEAD / HTTP/1.1\r\nConnection: close\r\nUser-Agent: jiyu-probe\r\n\r\n";

pub async fn classify(addr: SocketAddr, timeouts: Timeouts) -> Classification {
    let Ok(mut stream) = connect(addr, timeouts).await else {
        return Classification::Refused;
    };

    let mut first = [0u8; 1];
    match timeout(timeouts.greeting, stream.read(&mut first)).await {
        Ok(Ok(n)) if n > 0 => return Classification::SpeaksFirst,
        Ok(_) => return Classification::Closed,
        Err(_) => {}
    }

    let plain = exchange(&mut stream, timeouts).await;
    if plain == Answer::Http {
        return Classification::Web(Scheme::Http);
    }

    let handshake = if plain == Answer::BadRequest {
        timeouts.handshake_after_400
    } else {
        timeouts.answer
    };
    let tls = https(addr, timeouts, handshake).await;
    match (plain, tls) {
        (_, Answer::Http | Answer::BadRequest) => Classification::Web(Scheme::Https),
        (_, Answer::PlainHttp) | (Answer::BadRequest, _) => Classification::Web(Scheme::Http),
        (Answer::Other, _) | (_, Answer::Other) => Classification::NotHttp,
        (Answer::Silent, Answer::Silent) => Classification::Unresponsive,
        _ => Classification::Closed,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Answer {
    Http,
    PlainHttp,
    BadRequest,
    Other,
    Closed,
    Silent,
}

async fn connect(addr: SocketAddr, timeouts: Timeouts) -> std::io::Result<TcpStream> {
    match timeout(timeouts.answer, TcpStream::connect(addr)).await {
        Ok(result) => result,
        Err(elapsed) => Err(elapsed.into()),
    }
}

async fn exchange(stream: &mut (impl AsyncRead + AsyncWrite + Unpin), timeouts: Timeouts) -> Answer {
    if stream.write_all(PROBE_REQUEST).await.is_err() {
        return Answer::Closed;
    }
    let mut head = [0u8; STATUS_LINE_START];
    let mut filled = 0;
    while filled < head.len() {
        match timeout(timeouts.answer, stream.read(&mut head[filled..])).await {
            Err(_) if filled == 0 => return Answer::Silent,
            Ok(Ok(0) | Err(_)) if filled == 0 => return Answer::Closed,
            Err(_) | Ok(Ok(0) | Err(_)) => break,
            Ok(Ok(n)) => filled += n,
        }
    }
    let head = &head[..filled];
    if !head.starts_with(b"HTTP/") {
        return Answer::Other;
    }
    if head.len() == STATUS_LINE_START && head[VERSION..].starts_with(b" 400") {
        Answer::BadRequest
    } else {
        Answer::Http
    }
}

const VERSION: usize = "HTTP/1.1".len();

const STATUS_LINE_START: usize = "HTTP/1.1 400".len();

async fn https(addr: SocketAddr, timeouts: Timeouts, handshake: Duration) -> Answer {
    let Ok(stream) = connect(addr, timeouts).await else {
        return Answer::Closed;
    };
    let first = Arc::new(Mutex::new(Vec::new()));
    let stream = Recording {
        inner: stream,
        first: first.clone(),
    };
    let connector = TlsConnector::from(jiyu_pki::loopback::client_config());
    let name = ServerName::IpAddress(addr.ip().into());
    match timeout(handshake, connector.connect(name, stream)).await {
        Ok(Ok(mut tls)) => exchange(&mut tls, timeouts).await,
        Ok(Err(err)) => {
            let first = first.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if first.starts_with(b"HTTP/") {
                Answer::PlainHttp
            } else if went_away(&err) {
                Answer::Closed
            } else {
                Answer::Other
            }
        }
        Err(_) => Answer::Silent,
    }
}

const RECORDED: usize = "HTTP/".len();

struct Recording {
    inner: TcpStream,
    first: Arc<Mutex<Vec<u8>>>,
}

impl AsyncRead for Recording {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let before = buf.filled().len();
        let polled = Pin::new(&mut self.inner).poll_read(cx, buf);
        if polled.is_ready() {
            let mut first = self
                .first
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let room = RECORDED.saturating_sub(first.len());
            let read = &buf.filled()[before..];
            first.extend_from_slice(&read[..room.min(read.len())]);
        }
        polled
    }
}

impl AsyncWrite for Recording {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

fn went_away(err: &std::io::Error) -> bool {
    use std::io::ErrorKind::{BrokenPipe, ConnectionAborted, ConnectionReset, UnexpectedEof};
    matches!(
        err.kind(),
        UnexpectedEof | ConnectionReset | ConnectionAborted | BrokenPipe
    )
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use tokio::net::TcpListener;

    const FAST: Timeouts = Timeouts {
        greeting: Duration::from_millis(50),
        answer: Duration::from_millis(300),
        handshake_after_400: Duration::from_millis(300),
    };

    async fn serve<F, Fut>(handle: F) -> SocketAddr
    where
        F: Fn(TcpStream) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = Arc::new(handle);
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(handle(stream));
            }
        });
        addr
    }

    async fn answer_http(mut stream: impl AsyncRead + AsyncWrite + Unpin) {
        let mut buf = [0u8; 1024];
        let _ = stream.read(&mut buf).await;
        let _ = stream
            .write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n")
            .await;
    }

    #[tokio::test]
    async fn plain_http() {
        let addr = serve(answer_http).await;
        assert_eq!(classify(addr, FAST).await, Classification::Web(Scheme::Http));
    }

    fn tls_acceptor() -> tokio_rustls::TlsAcceptor {
        let cert = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        let key = rustls::pki_types::PrivateKeyDer::Pkcs8(cert.signing_key.serialize_der().into());
        let config = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![cert.cert.der().clone()], key)
        .unwrap();
        tokio_rustls::TlsAcceptor::from(Arc::new(config))
    }

    #[derive(Debug)]
    struct Always(Arc<rustls::sign::CertifiedKey>);

    impl rustls::server::ResolvesServerCert for Always {
        fn resolve(
            &self,
            _hello: rustls::server::ClientHello<'_>,
        ) -> Option<Arc<rustls::sign::CertifiedKey>> {
            Some(self.0.clone())
        }
    }

    fn x509_v1_acceptor() -> tokio_rustls::TlsAcceptor {
        use rustls::pki_types::pem::PemObject as _;
        use rustls::pki_types::{CertificateDer, PrivateKeyDer};

        let cert =
            CertificateDer::from_pem_slice(include_bytes!("../tests/fixtures/x509-v1.cert.pem")).unwrap();
        let key = PrivateKeyDer::from_pem_slice(include_bytes!("../tests/fixtures/x509-v1.key.pem")).unwrap();
        let key = rustls::crypto::aws_lc_rs::sign::any_supported_type(&key).unwrap();
        let config = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(Always(Arc::new(rustls::sign::CertifiedKey::new(
            vec![cert],
            key,
        )))));
        tokio_rustls::TlsAcceptor::from(Arc::new(config))
    }

    #[tokio::test]
    async fn https_with_the_version_1_certificate_libressl_makes_is_https() {
        let acceptor = x509_v1_acceptor();
        let addr = serve(move |s| {
            let acceptor = acceptor.clone();
            async move {
                if let Ok(tls) = acceptor.accept(s).await {
                    answer_http(tls).await;
                }
            }
        })
        .await;
        assert_eq!(classify(addr, FAST).await, Classification::Web(Scheme::Https));
    }

    #[tokio::test]
    async fn https() {
        let acceptor = tls_acceptor();

        let addr = serve(move |s| {
            let acceptor = acceptor.clone();
            async move {
                if let Ok(tls) = acceptor.accept(s).await {
                    answer_http(tls).await;
                }
            }
        })
        .await;
        assert_eq!(classify(addr, FAST).await, Classification::Web(Scheme::Https));
    }

    #[tokio::test]
    async fn plain_http_that_does_not_refuse_the_probe_is_not_asked_for_tls() {
        let tls_attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen = tls_attempts.clone();
        let addr = serve(move |mut stream| {
            let seen = seen.clone();
            async move {
                let mut buf = [0u8; 1024];
                if let Ok(n) = stream.read(&mut buf).await
                    && buf[..n].first() == Some(&0x16)
                {
                    seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                }
                let _ = stream
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
                    .await;
            }
        })
        .await;
        assert_eq!(classify(addr, FAST).await, Classification::Web(Scheme::Http));
        assert_eq!(tls_attempts.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn https_that_answers_plain_http_with_a_400_is_https() {
        let acceptor = tls_acceptor();
        let addr = serve(move |stream| {
            let acceptor = acceptor.clone();
            async move {
                let mut first = [0u8; 1];
                if stream.peek(&mut first).await.is_err() {
                    return;
                }
                if first[0] == 0x16 {
                    if let Ok(tls) = acceptor.accept(stream).await {
                        answer_http(tls).await;
                    }
                } else {
                    let mut stream = stream;
                    let mut buf = [0u8; 1024];
                    let _ = stream.read(&mut buf).await;
                    let _ = stream
                        .write_all(
                            b"HTTP/1.0 400 Bad Request\r\n\r\nClient sent an HTTP request to an HTTPS server.\n",
                        )
                        .await;
                }
            }
        })
        .await;
        assert_eq!(classify(addr, FAST).await, Classification::Web(Scheme::Https));
    }

    #[tokio::test]
    async fn plain_http_that_refuses_the_probe_and_holds_a_client_hello_is_not_waited_on_for_long() {
        let addr = serve(|mut stream| async move {
            let mut buf = [0u8; 1024];
            let Ok(n) = stream.read(&mut buf).await else {
                return;
            };
            if buf[..n].first() == Some(&0x16) {
                tokio::time::sleep(Duration::from_secs(5)).await;
                return;
            }
            let _ = stream
                .write_all(b"HTTP/1.1 400 Bad Request\r\nConnection: close\r\n\r\n")
                .await;
        })
        .await;
        let timeouts = Timeouts {
            greeting: Duration::from_millis(50),
            answer: Duration::from_secs(3),
            handshake_after_400: Duration::from_millis(200),
        };
        let started = std::time::Instant::now();
        assert_eq!(classify(addr, timeouts).await, Classification::Web(Scheme::Http));
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "the TLS handshake after a 400 is given a short time, not the answer's: {:?}",
            started.elapsed()
        );
    }

    #[tokio::test]
    async fn plain_http_busy_through_the_first_probe_and_answering_the_client_hello_is_plain_http() {
        let connections = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let addr = serve(move |mut stream| {
            let connections = connections.clone();
            async move {
                let mut buf = [0u8; 1024];
                if connections.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                    let _ = stream.read(&mut buf).await;
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    return;
                }
                let _ = stream.read(&mut buf).await;
                let _ = stream
                    .write_all(b"HTTP/1.1 400 Bad Request\r\nConnection: close\r\n\r\n")
                    .await;
            }
        })
        .await;
        assert_eq!(classify(addr, FAST).await, Classification::Web(Scheme::Http));
    }

    #[tokio::test]
    async fn server_that_speaks_first() {
        let addr = serve(|mut s| async move {
            let _ = s.write_all(b"SSH-2.0-OpenSSH_9.9\r\n").await;
            tokio::time::sleep(Duration::from_secs(1)).await;
        })
        .await;
        assert_eq!(classify(addr, FAST).await, Classification::SpeaksFirst);
    }

    #[tokio::test]
    async fn server_that_answers_with_something_else() {
        let addr = serve(|mut s| async move {
            let mut buf = [0u8; 1024];
            let _ = s.read(&mut buf).await;
            let _ = s.write_all(b"-ERR unknown command\r\n").await;
        })
        .await;
        assert_eq!(classify(addr, FAST).await, Classification::NotHttp);
    }

    #[tokio::test]
    async fn a_status_line_split_across_writes_is_still_http() {
        let addr = serve(|mut s| async move {
            let mut buf = [0u8; 1024];
            let _ = s.read(&mut buf).await;
            let _ = s.write_all(b"HT").await;
            let _ = s.flush().await;
            tokio::time::sleep(Duration::from_millis(50)).await;
            let _ = s.write_all(b"TP/1.1 400 Bad Request\r\n\r\n").await;
        })
        .await;
        assert_eq!(classify(addr, FAST).await, Classification::Web(Scheme::Http));
    }

    #[tokio::test]
    async fn a_few_bytes_and_a_close_are_an_answer_that_is_not_http() {
        let addr = serve(|mut s| async move {
            let mut buf = [0u8; 1024];
            let _ = s.read(&mut buf).await;
            let _ = s.write_all(b"OK").await;
        })
        .await;
        assert_eq!(classify(addr, FAST).await, Classification::NotHttp);
    }

    #[tokio::test]
    async fn a_few_bytes_and_then_nothing_are_an_answer_that_is_not_http() {
        let addr = serve(|mut s| async move {
            let mut buf = [0u8; 1024];
            let _ = s.read(&mut buf).await;
            let _ = s.write_all(b"HTTP").await;
            tokio::time::sleep(Duration::from_secs(5)).await;
        })
        .await;
        assert_eq!(classify(addr, FAST).await, Classification::NotHttp);
    }

    async fn after_the_request(reply: &'static [u8], then_close: bool) -> Answer {
        let (mut ours, mut theirs) = tokio::io::duplex(1024);
        let server = tokio::spawn(async move {
            let mut request = vec![0; PROBE_REQUEST.len()];
            theirs.read_exact(&mut request).await.unwrap();
            theirs.write_all(reply).await.unwrap();
            (!then_close).then_some(theirs)
        });
        let answer = exchange(&mut ours, FAST).await;
        drop(server.await.unwrap());
        answer
    }

    #[tokio::test]
    async fn bytes_that_arrived_are_the_answer_however_the_rest_fails_to_come() {
        for then_close in [true, false] {
            assert_eq!(after_the_request(b"OK", then_close).await, Answer::Other);
            assert_eq!(after_the_request(b"HTTP/1.0", then_close).await, Answer::Http);
        }
        assert_eq!(after_the_request(b"", true).await, Answer::Closed);
        assert_eq!(after_the_request(b"", false).await, Answer::Silent);
    }

    #[test]
    fn only_a_reply_says_what_a_port_speaks() {
        assert_eq!(
            Classification::Web(Scheme::Https).answer(),
            Learned::Http(Scheme::Https)
        );
        assert_eq!(
            Classification::SpeaksFirst.answer(),
            Learned::NotHttp(NotHttp::SpeaksFirst)
        );
        assert_eq!(
            Classification::NotHttp.answer(),
            Learned::NotHttp(NotHttp::Answered)
        );
        for nothing in [
            Classification::Unresponsive,
            Classification::Closed,
            Classification::Refused,
        ] {
            assert_eq!(nothing.answer(), Learned::Unknown, "{nothing:?}");
        }
    }

    #[tokio::test]
    async fn server_that_closes_before_it_is_asked_anything() {
        let addr = serve(|s| async move { drop(s) }).await;
        assert_eq!(classify(addr, FAST).await, Classification::Closed);
    }

    #[tokio::test]
    async fn server_that_closes_after_reading_the_request() {
        let addr = serve(|mut s| async move {
            let mut buf = [0u8; 1024];
            let _ = s.read(&mut buf).await;
            drop(s);
        })
        .await;
        assert_eq!(classify(addr, FAST).await, Classification::Closed);
    }

    #[tokio::test]
    async fn silent_server_is_retried_later() {
        let addr = serve(|s| async move {
            tokio::time::sleep(Duration::from_secs(5)).await;
            drop(s);
        })
        .await;
        assert_eq!(classify(addr, FAST).await, Classification::Unresponsive);
    }

    #[tokio::test]
    async fn closed_port() {
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let addr = socket.local_addr().unwrap();
        assert_eq!(classify(addr, FAST).await, Classification::Refused);
    }

    #[test]
    fn only_the_peer_dropping_the_connection_leaves_the_verdict_open() {
        use std::io::{Error, ErrorKind};

        for kind in [
            ErrorKind::UnexpectedEof,
            ErrorKind::ConnectionReset,
            ErrorKind::ConnectionAborted,
            ErrorKind::BrokenPipe,
        ] {
            assert!(went_away(&Error::from(kind)), "{kind:?} is the peer going");
        }
        for kind in [
            ErrorKind::InvalidData,
            ErrorKind::TimedOut,
            ErrorKind::ConnectionRefused,
            ErrorKind::PermissionDenied,
        ] {
            assert!(!went_away(&Error::from(kind)), "{kind:?} is not");
        }
    }
}
