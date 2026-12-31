use std::io;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::path::Path;
use std::sync::Arc;

use jiyu_core::health::{Check, Item};
use tokio::net::TcpListener;
use tokio::sync::mpsc;

pub fn fallback_addrs(port: u16) -> [String; 2] {
    [format!("127.0.0.1:{port}"), format!("[::1]:{port}")]
}

pub struct Taken {
    pub http: Vec<TcpListener>,
    pub https: Vec<TcpListener>,
    pub standard: bool,
    pub refused: Option<io::Error>,
}

impl Taken {
    pub fn others_hold_the_ports(&self) -> bool {
        match &self.refused {
            Some(err) => err.kind() == io::ErrorKind::AddrInUse,
            None => !self.standard,
        }
    }
}

pub async fn take(http_fallback: u16, https_fallback: u16) -> Taken {
    let http = from_launchd("http");
    if !http.is_empty() {
        let mut https = from_launchd("https");
        if https.is_empty() {
            https = bind_all(&fallback_addrs(https_fallback)).await;
        }
        return Taken {
            http,
            https,
            standard: true,
            refused: None,
        };
    }
    let mut refused = None;
    if cfg!(target_os = "linux") {
        match bind_standard().await {
            Ok([http, https]) => {
                return Taken {
                    http,
                    https,
                    standard: true,
                    refused: None,
                };
            }
            Err(err) => {
                tracing::warn!(%err, "jiyu could not bind ports 80 and 443");
                refused = Some(err);
            }
        }
    }
    Taken {
        http: bind_all(&fallback_addrs(http_fallback)).await,
        https: bind_all(&fallback_addrs(https_fallback)).await,
        standard: false,
        refused,
    }
}

pub fn for_the_network() -> Option<[std::net::TcpListener; 2]> {
    let mut sockets = jiyu_platform::service::LAN_SOCKETS.map(|name| {
        jiyu_platform::launchd::activate_sockets(name)
            .inspect_err(|err| tracing::error!(%name, %err, "taking the socket for the local network from launchd failed"))
            .ok()
            .and_then(|sockets| sockets.into_iter().next())
    });
    Some([sockets[0].take()?, sockets[1].take()?])
}

fn from_launchd(name: &str) -> Vec<TcpListener> {
    let sockets = match jiyu_platform::launchd::activate_sockets(name) {
        Ok(sockets) => sockets,
        Err(err) => {
            tracing::error!(
                %name,
                %err,
                "taking the sockets from launchd failed, so jiyu serves on its fallback ports; `jiyu doctor --fix` loads the LaunchAgent again"
            );
            Vec::new()
        }
    };
    sockets
        .into_iter()
        .filter_map(|socket| match TcpListener::from_std(socket) {
            Ok(listener) => {
                if let Ok(addr) = listener.local_addr() {
                    tracing::info!(%addr, "proxy listening on a socket from launchd");
                }
                Some(listener)
            }
            Err(err) => {
                tracing::error!(%name, %err, "using a socket from launchd failed; `jiyu doctor --fix` loads the LaunchAgent again");
                None
            }
        })
        .collect()
}

async fn bind_standard() -> io::Result<[Vec<TcpListener>; 2]> {
    let mut taken = [Vec::new(), Vec::new()];
    for (listeners, port) in taken.iter_mut().zip([80, 443]) {
        listeners.push(TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await?);
        match TcpListener::bind((Ipv6Addr::LOCALHOST, port)).await {
            Ok(listener) => listeners.push(listener),
            Err(err) => tracing::warn!(
                port,
                %err,
                "jiyu could not bind ::1, so names that resolve to IPv6 first may not connect"
            ),
        }
    }
    for listener in taken.iter().flatten() {
        if let Ok(addr) = listener.local_addr() {
            tracing::info!(%addr, "proxy listening on a standard port");
        }
    }
    Ok(taken)
}

pub struct Missing<'a> {
    pub refused: Option<&'a io::Error>,
    pub fallback: &'a str,
    pub by_service: bool,
    pub capable: Option<bool>,
    pub holders: Option<String>,
}

pub fn missing_cause(missing: &Missing) -> String {
    let fallback = missing.fallback;
    let meanwhile = format!("so jiyu can give out no URLs; it serves on {fallback} meanwhile");
    let retakes = if missing.by_service {
        ", and takes the standard ports by itself once they are free"
    } else {
        ""
    };
    let Some(err) = missing.refused else {
        return if missing.by_service {
            format!("launchd did not hand over ports 80 and 443, {meanwhile}{retakes}")
        } else {
            format!(
                "jiyu was not started by launchd, so it has no ports 80 and 443 and can give out \
                 no URLs; it serves on {fallback} meanwhile"
            )
        };
    };
    match err.kind() {
        io::ErrorKind::AddrInUse => {
            let held = missing.holders.clone().unwrap_or_else(|| {
                "by a process jiyu cannot see, perhaps another user's; \
                 `sudo ss -ltnp 'sport = :80 or sport = :443'` names it"
                    .to_owned()
            });
            format!("ports 80 and 443 are in use ({held}), {meanwhile}{retakes}")
        }
        io::ErrorKind::PermissionDenied => match (missing.capable, missing.by_service) {
            (Some(true), _) => format!(
                "Linux refused ports 80 and 443 ({err}) although this jiyu has cap_net_bind_service; \
                 a file system mounted nosuid ignores it, {meanwhile}"
            ),
            (_, true) => format!(
                "the jiyu systemd starts lacks cap_net_bind_service, so it may not bind ports 80 \
                 and 443 ({err}), {meanwhile}"
            ),
            (_, false) => format!(
                "jiyu was started by hand from a binary that may not bind ports 80 and 443 ({err}), \
                 {meanwhile}"
            ),
        },
        _ => format!("binding ports 80 and 443 failed ({err}), {meanwhile}"),
    }
}

async fn bind_all(addrs: &[String]) -> Vec<TcpListener> {
    let mut listeners = Vec::new();
    for addr in addrs {
        match TcpListener::bind(addr).await {
            Ok(listener) => {
                tracing::info!(%addr, "proxy listening");
                listeners.push(listener);
            }
            Err(err) => tracing::error!(%addr, %err, "{}", cannot_listen(addr, &err)),
        }
    }
    listeners
}

pub fn tls_config(
    dir: &Path,
    routes: jiyu_proxy::SharedRoutes,
    tld: crate::tld::Tld,
) -> anyhow::Result<(Arc<rustls::ServerConfig>, Arc<jiyu_pki::Resolver>)> {
    crate::ca::ensure(dir, tld)?;
    let authority = jiyu_pki::Authority::load(dir)?;
    let resolver = Arc::new(jiyu_pki::Resolver::new(authority, tld.as_str(), move |host| {
        routes.load().get(host).is_some()
    }));
    Ok((jiyu_proxy::tls_config(resolver.clone()), resolver))
}

fn cannot_listen(addr: &str, err: &std::io::Error) -> String {
    let port = addr.rsplit(':').next().unwrap_or(addr);
    if err.kind() == std::io::ErrorKind::AddrInUse {
        format!(
            "the proxy could not listen on {addr}, because another program listens there; \
             `lsof -nP -iTCP:{port} -sTCP:LISTEN` names it; stop it, then start jiyu again \
             with `jiyu daemon stop` and `jiyu daemon start`"
        )
    } else {
        format!("the proxy could not listen on {addr}: {err}")
    }
}

pub(super) fn ports_cause(taken: &Taken, ports: &crate::config::Ports, by_service: bool) -> String {
    let refused = taken.refused.as_ref();
    let kind = refused.map(std::io::Error::kind);
    let capable = if kind == Some(std::io::ErrorKind::PermissionDenied) {
        std::env::current_exe()
            .ok()
            .and_then(|exe| jiyu_platform::service::binary_binds_low_ports(&exe))
    } else {
        None
    };
    let holders = if kind == Some(std::io::ErrorKind::AddrInUse) {
        crate::standard_ports::held_by_this_user()
    } else {
        None
    };
    missing_cause(&Missing {
        refused,
        fallback: &format!("{} and {}", ports.http, ports.https),
        by_service,
        capable,
        holders,
    })
}

pub(super) async fn serve_http(
    core: &mpsc::Sender<super::state::Incoming>,
    proxy: &Arc<jiyu_proxy::Proxy>,
    http: Vec<tokio::net::TcpListener>,
    missing: Option<String>,
    tasks: &mut super::tasks::Tasks,
) {
    let standard = missing.is_none();
    super::health::report(
        core,
        Item::StandardPorts,
        match &missing {
            None => Check::Ok,
            Some(cause) => super::health::failing(cause),
        },
    )
    .await;
    for listener in http {
        if standard {
            tasks.spawn(
                "redirecting HTTP",
                jiyu_proxy::serve_redirect(listener, proxy.limits()),
            );
        } else {
            tasks.spawn("serving HTTP", jiyu_proxy::serve(listener, proxy.clone()));
        }
    }
}

pub(super) fn serve_https(
    routes: &jiyu_proxy::SharedRoutes,
    proxy: &Arc<jiyu_proxy::Proxy>,
    https: Vec<tokio::net::TcpListener>,
    data_dir: &Path,
    ssr: crate::ssr::Files,
    tld: crate::tld::Tld,
    tasks: &mut super::tasks::Tasks,
) -> bool {
    let ca_dir = data_dir.join("ca");
    let (config, resolver) = match tls_config(&ca_dir, routes.clone(), tld) {
        Ok(tls) => tls,
        Err(err) => {
            tracing::error!(
                dir = %ca_dir.display(),
                err = format!("{err:#}"),
                "HTTPS is unavailable, because jiyu could not load its CA; `jiyu trust --renew` makes a new one, which the next daemon that starts uses"
            );
            return false;
        }
    };
    tokio::task::spawn_blocking(move || {
        if let Err(err) = ssr.write_hooks() {
            tracing::error!(err = format!("{err:#}"), "writing the shell hooks failed");
        }
        if let Err(err) = ssr.write_bundle() {
            tracing::error!(err = format!("{err:#}"), "writing the CA bundle for SSR failed");
        }
    });
    for listener in https {
        tasks.spawn(
            "serving HTTPS",
            jiyu_proxy::serve_tls(listener, proxy.clone(), config.clone()),
        );
    }
    tasks.spawn("following the CA", follow_ca(resolver, ca_dir, tld));
    true
}

async fn follow_ca(resolver: Arc<jiyu_pki::Resolver>, dir: std::path::PathBuf, tld: crate::tld::Tld) {
    const EVERY: std::time::Duration = std::time::Duration::from_secs(5);
    let mut warned = false;
    loop {
        tokio::time::sleep(EVERY).await;
        match follow_ca_once(&resolver, &dir, tld) {
            Ok(Followed::Same) => warned = false,
            Ok(Followed::Adopted) => {
                warned = false;
                tracing::info!(dir = %dir.display(), "the CA changed; issuing from the new one");
            }
            Ok(Followed::ForAnotherTld) => {
                if !warned {
                    warned = true;
                    tracing::warn!(
                        dir = %dir.display(),
                        tld = %tld,
                        "the CA on disk was made for another TLD, so this daemon keeps issuing from the CA it has; \
                         `jiyu daemon stop` and `jiyu daemon start` move it onto the new TLD and CA"
                    );
                }
            }
            Err(err) => tracing::debug!(%err, "the CA on disk could not be read"),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Followed {
    Same,
    Adopted,
    ForAnotherTld,
}

fn follow_ca_once(
    resolver: &jiyu_pki::Resolver,
    dir: &Path,
    tld: crate::tld::Tld,
) -> Result<Followed, jiyu_pki::CaError> {
    let authority = jiyu_pki::Authority::load(dir)?;
    if !crate::tld::covers(dir, tld) {
        return Ok(Followed::ForAnotherTld);
    }
    Ok(if resolver.adopt(authority) {
        Followed::Adopted
    } else {
        Followed::Same
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ca_is_followed_only_while_it_vouches_for_the_daemons_tld() {
        let dir = tempfile::tempdir().unwrap();
        jiyu_pki::ca::generate(dir.path(), &["localhost"]).unwrap();
        let resolver = jiyu_pki::Resolver::new(
            jiyu_pki::Authority::load(dir.path()).unwrap(),
            "localhost",
            |_| true,
        );
        let tld = crate::tld::Tld::LOCALHOST;
        assert_eq!(
            follow_ca_once(&resolver, dir.path(), tld).unwrap(),
            Followed::Same
        );

        jiyu_pki::ca::renew(dir.path(), &["localhost"]).unwrap();
        assert_eq!(
            follow_ca_once(&resolver, dir.path(), tld).unwrap(),
            Followed::Adopted
        );
        assert_eq!(
            follow_ca_once(&resolver, dir.path(), tld).unwrap(),
            Followed::Same
        );

        jiyu_pki::ca::renew(dir.path(), &["test"]).unwrap();
        assert_eq!(
            follow_ca_once(&resolver, dir.path(), tld).unwrap(),
            Followed::ForAnotherTld
        );
        let test: crate::tld::Tld = "test".parse().unwrap();
        let restarted =
            jiyu_pki::Resolver::new(jiyu_pki::Authority::load(dir.path()).unwrap(), "test", |_| true);
        assert_eq!(
            follow_ca_once(&restarted, dir.path(), test).unwrap(),
            Followed::Same
        );
    }

    fn cause(
        refused: Option<io::ErrorKind>,
        by_service: bool,
        capable: Option<bool>,
        holders: Option<&str>,
    ) -> String {
        let refused = refused.map(io::Error::from);
        missing_cause(&Missing {
            refused: refused.as_ref(),
            fallback: "8480 and 8443",
            by_service,
            capable,
            holders: holders.map(str::to_owned),
        })
    }

    #[test]
    fn a_daemon_launchd_did_not_hand_the_ports_to_says_so_as_before() {
        assert_eq!(
            cause(None, true, None, None),
            "launchd did not hand over ports 80 and 443, so jiyu can give out no URLs; it serves on \
             8480 and 8443 meanwhile, and takes the standard ports by itself once they are free"
        );
        assert!(cause(None, false, None, None).starts_with("jiyu was not started by launchd"));
    }

    #[test]
    fn ports_in_use_name_their_holder_and_promise_to_come_back() {
        let said = cause(
            Some(io::ErrorKind::AddrInUse),
            true,
            None,
            Some("port 80 held by caddy (pid 12), a process of yours"),
        );
        assert!(said.contains("caddy (pid 12)"), "{said}");
        assert!(said.contains("can give out no URLs"), "{said}");
        assert!(said.ends_with("once they are free"), "{said}");

        let unseen = cause(Some(io::ErrorKind::AddrInUse), false, None, None);
        assert!(unseen.contains("sudo ss -ltnp"), "{unseen}");
        assert!(!unseen.contains("once they are free"), "{unseen}");
    }

    #[test]
    fn a_refused_bind_says_whether_the_capability_is_missing() {
        let missing = cause(Some(io::ErrorKind::PermissionDenied), true, Some(false), None);
        assert!(missing.contains("lacks cap_net_bind_service"), "{missing}");
        let ignored = cause(Some(io::ErrorKind::PermissionDenied), true, Some(true), None);
        assert!(ignored.contains("nosuid"), "{ignored}");
        let by_hand = cause(Some(io::ErrorKind::PermissionDenied), false, None, None);
        assert!(by_hand.starts_with("jiyu was started by hand"), "{by_hand}");
    }

    #[test]
    fn only_ports_another_process_holds_are_worth_waiting_for() {
        let taken = |standard, refused: Option<io::ErrorKind>| Taken {
            http: Vec::new(),
            https: Vec::new(),
            standard,
            refused: refused.map(io::Error::from),
        };
        assert!(taken(false, None).others_hold_the_ports());
        assert!(!taken(true, None).others_hold_the_ports());
        assert!(taken(false, Some(io::ErrorKind::AddrInUse)).others_hold_the_ports());
        assert!(!taken(false, Some(io::ErrorKind::PermissionDenied)).others_hold_the_ports());
    }

    #[test]
    fn a_port_in_use_says_how_to_find_what_holds_it() {
        let err = std::io::Error::from(std::io::ErrorKind::AddrInUse);
        let said = cannot_listen("127.0.0.1:8443", &err);
        assert!(said.contains("127.0.0.1:8443"), "{said}");
        assert!(said.contains("another program listens there"), "{said}");
        assert!(said.contains("`lsof -nP -iTCP:8443 -sTCP:LISTEN`"), "{said}");
        let said = cannot_listen("[::1]:8080", &err);
        assert!(said.contains("-iTCP:8080 "), "{said}");
    }

    #[test]
    fn another_failure_keeps_the_os_reason_beside_the_address() {
        let err = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        let said = cannot_listen("127.0.0.1:80", &err);
        assert!(
            said.starts_with("the proxy could not listen on 127.0.0.1:80: "),
            "{said}"
        );
    }
}
