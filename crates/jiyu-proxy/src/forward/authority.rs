use hyper::{Request, header};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Authority {
    pub(super) host: String,
    pub(super) port: Option<u16>,
}

impl Authority {
    fn parse(raw: &str) -> Option<Self> {
        let (name, rest) = if let Some(inside) = raw.strip_prefix('[') {
            let (literal, rest) = inside.split_once(']')?;
            literal.parse::<std::net::Ipv6Addr>().ok()?;
            (&raw[..literal.len() + 2], rest)
        } else {
            let end = raw.find(':').unwrap_or(raw.len());
            let name = raw[..end].strip_suffix('.').unwrap_or(&raw[..end]);
            let name_ok = name.split('.').all(|label| {
                !label.is_empty()
                    && label
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            });
            if !name_ok {
                return None;
            }
            (name, &raw[end..])
        };
        let port = match rest.strip_prefix(':') {
            None if rest.is_empty() => None,
            Some(digits) if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) => {
                Some(digits.parse().ok()?)
            }
            _ => return None,
        };
        Some(Self {
            host: name.to_ascii_lowercase(),
            port,
        })
    }
}

impl std::fmt::Display for Authority {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.host)?;
        match self.port {
            Some(port) => write!(f, ":{port}"),
            None => Ok(()),
        }
    }
}

pub(super) const NO_HOST: &str = "The request has no Host header.\n";

pub(super) const INVALID_HOST: &str = "The request has an invalid Host header.\n";

pub(super) fn request_authority<B>(req: &Request<B>) -> Result<Authority, &'static str> {
    let raw = match req.headers().get(header::HOST) {
        Some(value) => value.to_str().ok(),
        None => match req.uri().authority() {
            Some(authority) => Some(authority.as_str()),
            None => return Err(NO_HOST),
        },
    };
    raw.and_then(Authority::parse).ok_or(INVALID_HOST)
}

pub(super) fn is_loopback(host: &str) -> bool {
    jiyu_core::reserve::is_loopback(host.trim_start_matches('[').trim_end_matches(']'))
}

#[cfg(test)]
mod tests {
    use hyper::header::HeaderValue;

    use super::*;

    fn with_host(host: &str) -> Request<()> {
        Request::builder().header(header::HOST, host).body(()).unwrap()
    }

    fn host_of<B>(req: &Request<B>) -> Option<String> {
        request_authority(req).ok().map(|authority| authority.host)
    }

    fn forwarded_as(host: &str) -> Result<String, &'static str> {
        request_authority(&with_host(host)).map(|authority| authority.to_string())
    }

    #[test]
    fn a_host_with_anything_but_a_name_and_a_port_is_refused() {
        for host in [
            "main.shop.localhost:1@evil.example",
            "user@main.shop.localhost",
            "main.shop.localhost:x",
            "main.shop.localhost:+443",
            "main.shop.localhost:443\"<",
            "main.shop.localhost:",
            "main.shop.localhost:65536",
            "main.shop.localhost:1:2",
            "main.shop.localhost/x",
            "",
            ".",
            ":443",
            "[::1",
            "[]:443",
            "[::1]x",
            "[::1]:",
            "[evil.example]",
            ".foo",
            "a..b",
            "foo..",
            "[:]",
            "[1.2.3.4]",
            "[...]",
        ] {
            assert_eq!(
                forwarded_as(host),
                Err("The request has an invalid Host header.\n"),
                "{host}"
            );
        }
    }

    #[test]
    fn a_host_is_forwarded_as_its_lowercase_name_and_port() {
        assert_eq!(
            forwarded_as("Main.Shop.Localhost.:443").as_deref(),
            Ok("main.shop.localhost:443")
        );
        assert_eq!(
            forwarded_as("main.shop.localhost:08480").as_deref(),
            Ok("main.shop.localhost:8480")
        );
        assert_eq!(
            forwarded_as("Main.Shop.localhost").as_deref(),
            Ok("main.shop.localhost")
        );
        assert_eq!(forwarded_as("[::1]:8480").as_deref(), Ok("[::1]:8480"));
        assert_eq!(forwarded_as("[::1]").as_deref(), Ok("[::1]"));
        assert_eq!(forwarded_as("[::ABCD]:8080").as_deref(), Ok("[::abcd]:8080"));
    }

    #[test]
    fn a_uri_authority_with_userinfo_is_refused() {
        let req = Request::builder()
            .uri("https://x@main.shop.localhost/x")
            .body(())
            .unwrap();
        assert_eq!(
            request_authority(&req),
            Err("The request has an invalid Host header.\n")
        );
    }

    #[test]
    fn a_request_naming_no_host_is_told_so() {
        let req = Request::builder().uri("/x").body(()).unwrap();
        assert_eq!(request_authority(&req), Err("The request has no Host header.\n"));
    }

    #[test]
    fn a_host_that_is_not_ascii_is_invalid_rather_than_missing() {
        let host = HeaderValue::from_bytes(b"caf\xc3\xa9.localhost").unwrap();
        let req = Request::builder().header(header::HOST, host).body(()).unwrap();
        assert_eq!(
            request_authority(&req),
            Err("The request has an invalid Host header.\n")
        );
    }

    #[test]
    fn host_is_lowercased_without_port_or_trailing_dot() {
        assert_eq!(
            host_of(&with_host("Main.Shop.localhost:8480")).as_deref(),
            Some("main.shop.localhost")
        );
        assert_eq!(
            host_of(&with_host("main.shop.localhost.")).as_deref(),
            Some("main.shop.localhost")
        );
        assert_eq!(host_of(&with_host("[::1]:8480")).as_deref(), Some("[::1]"));
    }

    #[test]
    fn http2_requests_carry_the_host_in_the_uri() {
        let req = Request::builder()
            .uri("https://main.shop.localhost/x")
            .body(())
            .unwrap();
        assert_eq!(host_of(&req).as_deref(), Some("main.shop.localhost"));
    }
}

#[cfg(test)]
mod properties {
    use proptest::prelude::*;

    use super::*;

    proptest! {
        #![proptest_config(ProptestConfig { cases: 256, ..ProptestConfig::default() })]

        #[test]
        fn a_name_and_a_port_are_forwarded_lowercased(
            name in "[A-Za-z0-9][A-Za-z0-9_-]{0,9}(\\.[A-Za-z0-9_-]{1,10}){0,3}",
            dot in any::<bool>(),
            port in proptest::option::of(any::<u16>()),
        ) {
            let raw = format!(
                "{name}{}{}",
                if dot { "." } else { "" },
                port.map_or_else(String::new, |port| format!(":{port}"))
            );
            let authority = Authority::parse(&raw).unwrap();
            prop_assert_eq!(&authority.host, &name.to_ascii_lowercase());
            prop_assert_eq!(authority.port, port);
        }

        #[test]
        fn whatever_is_accepted_is_a_bare_name_and_port_that_reads_back_the_same(raw in "[ -~]{0,30}") {
            if let Some(authority) = Authority::parse(&raw) {
                let shown = authority.to_string();
                prop_assert!(
                    shown.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._:[]".contains(&b)),
                    "{shown}"
                );
                prop_assert!(!shown.bytes().any(|b| b.is_ascii_uppercase()), "{shown}");
                prop_assert_eq!(Authority::parse(&shown), Some(authority));
            }
        }
    }
}
