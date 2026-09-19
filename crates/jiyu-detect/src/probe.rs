//! Deciding whether a listening socket speaks HTTP or HTTPS (ADR 0007).
//!
//! The checks go from passive to active: first wait to see whether the
//! server speaks first (SSH, MySQL, SMTP do), then send an HTTP request, and
//! only then try a TLS handshake.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, verify_tls12_signature, verify_tls13_signature};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, SignatureScheme};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_rustls::TlsConnector;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scheme {
    Http,
    Https,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Classification {
    Web(Scheme),
    /// The server sent data before receiving anything, as SSH and MySQL do.
    SpeaksFirst,
    /// The server answered, but not with HTTP.
    NotHttp,
    /// The server accepted the connection but did not answer in time.
    /// It may still be starting, so the caller should try again later.
    Unresponsive,
    /// Nothing is listening any more.
    Refused,
}

#[derive(Clone, Copy, Debug)]
pub struct Timeouts {
    /// How long to wait for a server that speaks first.
    pub greeting: Duration,
    /// How long to wait for an answer to each request or handshake.
    pub answer: Duration,
}

impl Default for Timeouts {
    fn default() -> Self {
        Self {
            greeting: Duration::from_millis(150),
            answer: Duration::from_secs(1),
        }
    }
}

/// The request sent to find out whether a server speaks HTTP.
///
/// It has no `Host` header. HTTP/1.1 requires one, so HTTP servers reject the
/// request with 400 before it reaches the application. Node.js does this in
/// its parser, which keeps the probe from triggering work such as Next.js
/// compiling its first page. Any status line is enough to tell HTTP.
const PROBE_REQUEST: &[u8] = b"HEAD / HTTP/1.1\r\nConnection: close\r\nUser-Agent: jiyu-probe\r\n\r\n";

pub async fn classify(addr: SocketAddr, timeouts: Timeouts) -> Classification {
    let Ok(mut stream) = connect(addr, timeouts).await else {
        return Classification::Refused;
    };

    let mut first = [0u8; 1];
    match timeout(timeouts.greeting, stream.read(&mut first)).await {
        Ok(Ok(n)) if n > 0 => return Classification::SpeaksFirst,
        Ok(_) => return Classification::NotHttp,
        Err(_) => {}
    }

    let plain = exchange(&mut stream, timeouts).await;
    if plain == Answer::Http {
        return Classification::Web(Scheme::Http);
    }

    match https(addr, timeouts).await {
        Answer::Http => Classification::Web(Scheme::Https),
        Answer::Silent if plain == Answer::Silent => Classification::Unresponsive,
        _ => Classification::NotHttp,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Answer {
    Http,
    Other,
    Silent,
}

async fn connect(addr: SocketAddr, timeouts: Timeouts) -> std::io::Result<TcpStream> {
    match timeout(timeouts.answer, TcpStream::connect(addr)).await {
        Ok(result) => result,
        Err(elapsed) => Err(elapsed.into()),
    }
}

/// Sends the probe request and reads the start of the answer.
async fn exchange(stream: &mut (impl AsyncRead + AsyncWrite + Unpin), timeouts: Timeouts) -> Answer {
    if stream.write_all(PROBE_REQUEST).await.is_err() {
        return Answer::Other;
    }
    let mut head = [0u8; 5];
    let mut filled = 0;
    while filled < head.len() {
        match timeout(timeouts.answer, stream.read(&mut head[filled..])).await {
            Err(_) => {
                return if filled == 0 {
                    Answer::Silent
                } else {
                    Answer::Other
                };
            }
            Ok(Ok(0)) | Ok(Err(_)) => return Answer::Other,
            Ok(Ok(n)) => filled += n,
        }
    }
    if &head == b"HTTP/" {
        Answer::Http
    } else {
        Answer::Other
    }
}

async fn https(addr: SocketAddr, timeouts: Timeouts) -> Answer {
    let Ok(stream) = connect(addr, timeouts).await else {
        return Answer::Other;
    };
    let connector = TlsConnector::from(probe_tls_config());
    let name = ServerName::IpAddress(addr.ip().into());
    match timeout(timeouts.answer, connector.connect(name, stream)).await {
        Ok(Ok(mut tls)) => exchange(&mut tls, timeouts).await,
        Ok(Err(_)) => Answer::Other,
        Err(_) => Answer::Silent,
    }
}

/// TLS settings for probing only: any certificate is accepted, because the
/// probe only asks whether the server speaks TLS and sends no user data.
fn probe_tls_config() -> Arc<ClientConfig> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .expect("ring supports the default protocol versions")
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AcceptAnyCertificate(provider)))
        .with_no_client_auth();
    Arc::new(config)
}

#[derive(Debug)]
struct AcceptAnyCertificate(Arc<CryptoProvider>);

impl ServerCertVerifier for AcceptAnyCertificate {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(message, cert, dss, &self.0.signature_verification_algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(message, cert, dss, &self.0.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    const FAST: Timeouts = Timeouts {
        greeting: Duration::from_millis(50),
        answer: Duration::from_millis(300),
    };

    /// Starts a server that handles each connection with `handle`.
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

    #[tokio::test]
    async fn https() {
        let cert = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        let key = rustls::pki_types::PrivateKeyDer::Pkcs8(cert.signing_key.serialize_der().into());
        let config =
            rustls::ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(vec![cert.cert.der().clone()], key)
                .unwrap();
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));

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
        // Bound but not listening: connections are refused, and the port stays
        // reserved so a test running in parallel cannot start listening on it.
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let addr = socket.local_addr().unwrap();
        assert_eq!(classify(addr, FAST).await, Classification::Refused);
    }
}
