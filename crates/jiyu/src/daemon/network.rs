use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use jiyu_api::{AddressChange, Network};
use jiyu_core::health::{Check, Item};
use jiyu_core::lan;
use jiyu_platform::mdns::{Advertiser, Heard, Interface, Record, Refusal};
use jiyu_proxy::{Routes, SharedRoutes};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

use super::state;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Shared {
    pub names: BTreeMap<String, String>,
    pub network: Network,
}

pub type Published = watch::Receiver<Option<Arc<Shared>>>;

pub const ADDRS: [&str; 2] = ["0.0.0.0:80", "0.0.0.0:443"];

const UNSUPPORTED: &str =
    "jiyu cannot share on the local network on this OS, so `lan = true` in the config does nothing here";

const OFF: &str = "not shared; `lan = true` in the config shares every URL on the local network";

pub struct Parts {
    pub config: crate::config::Watched,
    pub routes: SharedRoutes,
    pub tld: crate::tld::Tld,
    pub core: mpsc::Sender<state::Incoming>,
    pub ca_dir: PathBuf,
    pub addrs: [String; 2],
    pub advertiser: Option<Box<dyn Advertiser>>,
    pub interfaces: fn() -> Vec<Interface>,
    pub publish: watch::Sender<Option<Arc<Shared>>>,
    pub dev_connections: jiyu_proxy::DevConnections,
}

pub async fn run(parts: Parts) {
    let Parts {
        mut config,
        routes,
        tld,
        core,
        ca_dir,
        addrs,
        mut advertiser,
        interfaces,
        publish,
        dev_connections,
    } = parts;
    let mut sharing = Sharing {
        tld,
        ..Sharing::default()
    };
    let mut serving: Option<Serving> = None;
    let mut reported: Option<Check> = None;
    let mut published_routes = routes.subscribe();
    let mut tick = tokio::time::interval(super::health::every(Item::Network));
    loop {
        tokio::select! {
            _ = tick.tick() => {}
            changed = published_routes.changed() => {
                if changed.is_err() {
                    return;
                }
            }
            Ok(()) = config.changed() => {}
        }
        let lan = config.borrow_and_update().lan;
        let check = if !lan {
            serving = None;
            if let Some(advertiser) = advertiser.as_deref_mut() {
                advertiser.advertise(&BTreeSet::new());
            }
            publish.send_replace(None);
            Check::TurnedOff {
                cause: OFF.to_owned(),
            }
        } else if let Some(advertiser) = advertiser.as_deref_mut() {
            let started = match serving.take() {
                Some(serving) => Ok(serving),
                None => Serving::start(&ca_dir, &addrs, dev_connections.clone()).await,
            };
            match started {
                Ok(started) => {
                    let found = interfaces();
                    started.answer_on(&found);
                    let heard = sharing.share(&routes.load(), &found, advertiser, &started);
                    serving = Some(started);
                    publish.send_replace(Some(Arc::new(sharing.shared())));
                    match heard.refusal {
                        None => Check::Ok,
                        Some(refusal) => Check::Failing {
                            cause: cause_of(&refusal),
                        },
                    }
                }
                Err(cause) => Check::Failing { cause },
            }
        } else {
            Check::Failing {
                cause: UNSUPPORTED.to_owned(),
            }
        };
        if reported.as_ref() != Some(&check) {
            if !super::health::send(&core, Item::Network, check.clone()).await {
                return;
            }
            if let Check::Failing { cause } = &check {
                tracing::warn!(%cause, "the URLs cannot be shared on the local network");
            }
            reported = Some(check);
        }
    }
}

fn cause_of(refusal: &Refusal) -> String {
    match refusal {
        Refusal::NoPermission => format!("{refusal}, so no device can find the shared names"),
        Refusal::Failed(_) => format!("the shared names cannot be announced: {refusal}"),
    }
}

#[derive(Default)]
struct Sharing {
    tld: crate::tld::Tld,
    names: BTreeMap<String, String>,
    refused: BTreeSet<String>,
    addresses: Vec<String>,
    last_on: Vec<String>,
    changed: Option<AddressChange>,
}

impl Sharing {
    fn share(
        &mut self,
        routes: &Routes,
        interfaces: &[Interface],
        advertiser: &mut dyn Advertiser,
        serving: &Serving,
    ) -> Heard {
        self.follow(interfaces);
        for _ in 0..8 {
            let hosts: BTreeSet<String> = routes.hosts().map(str::to_owned).collect();
            self.names = lan::assign(&self.names, &hosts, self.tld.as_str(), &self.refused);
            serving.publish(routes, &self.names);
            let records = records(routes, &self.names, interfaces);
            let heard = advertiser.advertise(&records);
            if heard.conflicts.is_empty() {
                return heard;
            }
            tracing::info!(names = ?heard.conflicts, "another device answers for these names; taking the next ones");
            self.refused.extend(heard.conflicts);
        }
        Heard::default()
    }

    fn follow(&mut self, interfaces: &[Interface]) {
        let mut now: Vec<String> = interfaces.iter().map(|i| i.addr.to_string()).collect();
        now.sort();
        now.dedup();
        if now == self.addresses {
            return;
        }
        if now.is_empty() {
            self.addresses = now;
            return;
        }
        if !self.last_on.is_empty() && now != self.last_on {
            tracing::info!(from = ?self.last_on, to = ?now, "the address on the local network changed");
            self.changed = Some(AddressChange {
                from: std::mem::take(&mut self.last_on),
                at: super::starts::now(),
            });
        }
        self.last_on.clone_from(&now);
        self.addresses = now;
    }

    fn shared(&self) -> Shared {
        Shared {
            names: self.names.clone(),
            network: Network {
                addresses: self.addresses.clone(),
                changed: self.changed.clone(),
            },
        }
    }
}

fn records(routes: &Routes, names: &BTreeMap<String, String>, interfaces: &[Interface]) -> BTreeSet<Record> {
    names
        .iter()
        .filter(|(host, _)| routes.running(host).is_some())
        .flat_map(|(_, name)| {
            interfaces.iter().map(|interface| Record {
                name: name.clone(),
                interface: interface.index,
                addr: interface.addr,
            })
        })
        .collect()
}

struct Serving {
    routes: SharedRoutes,
    proxy: Arc<jiyu_proxy::Proxy>,
    local: Vec<std::net::SocketAddr>,
    tasks: Vec<JoinHandle<()>>,
}

impl Serving {
    async fn start(
        ca_dir: &Path,
        addrs: &[String; 2],
        dev_connections: jiyu_proxy::DevConnections,
    ) -> Result<Self, String> {
        let dir = ca_dir.to_owned();
        let authority = tokio::task::spawn_blocking(move || {
            crate::ca::ensure_network(&dir)?;
            Ok::<_, anyhow::Error>(jiyu_pki::Authority::load(&dir)?)
        })
        .await
        .map_err(|err| err.to_string())?
        .map_err(|err| format!("the CA for the local network could not be made: {err:#}"))?;

        let [http, https] = addrs;
        let bind = |addr: String| async move {
            TcpListener::bind(&addr).await.map_err(|err| {
                format!("{addr} could not be taken ({err}), so no device can open the shared names")
            })
        };
        let http = bind(http.clone()).await?;
        let https = bind(https.clone()).await?;

        let routes = jiyu_proxy::routes::shared(Routes::default());
        let lookup = routes.clone();
        let resolver =
            jiyu_pki::Resolver::new(authority, lan::TLD, move |host| lookup.load().get(host).is_some());
        let proxy = Arc::new(
            jiyu_proxy::Proxy::new(routes.clone())
                .sharing(dev_connections)
                .checking_owners(super::owner_check()),
        );
        proxy.answer_only_on(Vec::new());
        let tls = jiyu_proxy::tls_config(Arc::new(resolver));
        let local: Vec<std::net::SocketAddr> = [&http, &https]
            .into_iter()
            .filter_map(|listener| listener.local_addr().ok())
            .collect();
        tracing::info!(addrs = ?local, "sharing the URLs on the local network");
        Ok(Self {
            routes,
            proxy: proxy.clone(),
            local,
            tasks: vec![
                tokio::spawn(jiyu_proxy::serve_redirect_for(http, proxy.clone())),
                tokio::spawn(jiyu_proxy::serve_tls(https, proxy, tls)),
            ],
        })
    }

    fn answer_on(&self, interfaces: &[Interface]) {
        self.proxy.answer_only_on(
            interfaces
                .iter()
                .map(|interface| std::net::IpAddr::V4(interface.addr))
                .collect(),
        );
    }

    fn publish(&self, local: &Routes, names: &BTreeMap<String, String>) {
        let routes = lan::routes(local, names);
        if *self.routes.load() != routes {
            self.proxy.set_upstream_hosts(lan::upstream_hosts(names));
            self.routes.publish(routes);
        }
    }
}

impl Drop for Serving {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
        self.proxy.close_connections();
        self.routes.publish(Routes::default());
        tracing::info!(addrs = ?self.local, "stopped sharing the URLs on the local network");
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;
    use std::sync::Mutex;

    use jiyu_core::server::{Scheme, Upstream};
    use jiyu_proxy::Route;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;

    #[derive(Default)]
    struct Air {
        announced: BTreeSet<Record>,
        others: BTreeSet<String>,
        refusal: Option<Refusal>,
    }

    struct Fake(Arc<Mutex<Air>>);

    impl Advertiser for Fake {
        fn advertise(&mut self, records: &BTreeSet<Record>) -> Heard {
            let mut network = self.0.lock().unwrap();
            let conflicts: BTreeSet<String> = records
                .iter()
                .filter(|record| network.others.contains(&record.name))
                .map(|record| record.name.clone())
                .collect();
            network.announced = records
                .iter()
                .filter(|record| !conflicts.contains(&record.name))
                .cloned()
                .collect();
            Heard {
                conflicts,
                refusal: network.refusal.clone(),
            }
        }
    }

    fn wifi(last: u8) -> Vec<Interface> {
        vec![Interface {
            name: "en0".to_owned(),
            index: 11,
            addr: Ipv4Addr::new(192, 168, 1, last),
        }]
    }

    fn running(port: u16) -> Route {
        Route::Running {
            upstream: Upstream {
                addr: ([127, 0, 0, 1], port).into(),
                scheme: Scheme::Http,
            },
            pid: 1,
        }
    }

    fn table() -> Routes {
        [
            ("main.shop.localhost".to_owned(), running(5173)),
            ("old.shop.localhost".to_owned(), Route::Stopped),
        ]
        .into_iter()
        .collect()
    }

    async fn serving() -> (Serving, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let addrs = ["127.0.0.1:0".to_owned(), "127.0.0.1:0".to_owned()];
        (
            Serving::start(dir.path(), &addrs, jiyu_proxy::DevConnections::default())
                .await
                .unwrap(),
            dir,
        )
    }

    fn names(announced: &BTreeSet<Record>) -> Vec<&str> {
        let mut names: Vec<&str> = announced.iter().map(|r| r.name.as_str()).collect();
        names.dedup();
        names
    }

    #[tokio::test]
    async fn the_running_names_are_announced_with_the_address_and_every_name_is_served() {
        let (serving, _dir) = serving().await;
        let network = Arc::new(Mutex::new(Air::default()));
        let mut sharing = Sharing::default();
        let heard = sharing.share(&table(), &wifi(5), &mut Fake(network.clone()), &serving);
        assert_eq!(heard.refusal, None);

        let announced = network.lock().unwrap().announced.clone();
        assert_eq!(
            names(&announced),
            ["main-shop.local"],
            "a stopped name is not announced"
        );
        assert!(
            announced
                .iter()
                .all(|r| r.addr == Ipv4Addr::new(192, 168, 1, 5) && r.interface == 11)
        );
        assert!(
            serving.routes.load().get("old-shop.local").is_some(),
            "but it is served"
        );
        assert_eq!(sharing.shared().names["main.shop.localhost"], "main-shop.local");
    }

    #[tokio::test]
    async fn a_name_another_device_holds_is_given_up_for_the_next() {
        let (serving, _dir) = serving().await;
        let network = Arc::new(Mutex::new(Air {
            others: BTreeSet::from(["main-shop.local".to_owned()]),
            ..Air::default()
        }));
        let mut sharing = Sharing::default();
        sharing.share(&table(), &wifi(5), &mut Fake(network.clone()), &serving);

        assert_eq!(names(&network.lock().unwrap().announced), ["main-shop-2.local"]);
        assert_eq!(sharing.shared().names["main.shop.localhost"], "main-shop-2.local");
        assert!(serving.routes.load().get("main-shop-2.local").is_some());
        assert!(
            serving.routes.load().get("main-shop.local").is_none(),
            "the other device's"
        );
    }

    #[tokio::test]
    async fn a_new_address_is_announced_and_the_change_is_kept() {
        let (serving, _dir) = serving().await;
        let network = Arc::new(Mutex::new(Air::default()));
        let mut sharing = Sharing::default();
        sharing.share(&table(), &wifi(5), &mut Fake(network.clone()), &serving);
        assert_eq!(
            sharing.shared().network.changed,
            None,
            "the first address is no change"
        );

        sharing.share(&table(), &[], &mut Fake(network.clone()), &serving);
        assert!(network.lock().unwrap().announced.is_empty());
        assert!(
            sharing.shared().network.addresses.is_empty(),
            "on no network, no address is shared"
        );
        assert_eq!(sharing.shared().network.changed, None);
        sharing.share(&table(), &wifi(9), &mut Fake(network.clone()), &serving);

        let announced = network.lock().unwrap().announced.clone();
        assert!(announced.iter().all(|r| r.addr == Ipv4Addr::new(192, 168, 1, 9)));
        let shared = sharing.shared().network;
        assert_eq!(shared.addresses, ["192.168.1.9"]);
        assert_eq!(
            shared.changed.map(|c| c.from),
            Some(vec!["192.168.1.5".to_owned()])
        );
        assert_eq!(
            sharing.shared().names["main.shop.localhost"],
            "main-shop.local",
            "the name stays"
        );
    }

    #[tokio::test]
    async fn coming_back_on_the_same_address_is_no_change() {
        let (serving, _dir) = serving().await;
        let network = Arc::new(Mutex::new(Air::default()));
        let mut sharing = Sharing::default();
        sharing.share(&table(), &wifi(5), &mut Fake(network.clone()), &serving);
        sharing.share(&table(), &[], &mut Fake(network.clone()), &serving);
        sharing.share(&table(), &wifi(5), &mut Fake(network), &serving);

        let shared = sharing.shared().network;
        assert_eq!(shared.addresses, ["192.168.1.5"]);
        assert_eq!(shared.changed, None);
    }

    #[tokio::test(start_paused = true)]
    async fn no_permission_is_a_failing_row_that_says_where_to_give_it() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("config.toml"), "lan = true\n").unwrap();
        let network = Arc::new(Mutex::new(Air {
            refusal: Some(Refusal::NoPermission),
            ..Air::default()
        }));
        let (core, mut rx) = mpsc::channel(4);
        let (publish, published) = watch::channel(None);
        let ca = tempfile::tempdir().unwrap();
        let (config, following) =
            crate::config::follow_every(dir.path().to_owned(), std::time::Duration::from_millis(20))
                .await
                .unwrap();
        let following = tokio::spawn(following);
        let task = tokio::spawn(run(Parts {
            config,
            routes: jiyu_proxy::routes::shared(table()),
            tld: crate::tld::Tld::default(),
            core,
            ca_dir: ca.path().to_owned(),
            addrs: ["127.0.0.1:0".to_owned(), "127.0.0.1:0".to_owned()],
            advertiser: Some(Box::new(Fake(network.clone()))),
            interfaces: || wifi(5),
            publish,
            dev_connections: jiyu_proxy::DevConnections::default(),
        }));
        let Some(state::Incoming::Plain(state::Msg::Health { item, check })) = rx.recv().await else {
            panic!("the first look reports");
        };
        assert_eq!(item, Item::Network);
        let Check::Failing { cause } = check else {
            panic!("no permission is a failure: {check:?}");
        };
        assert!(cause.contains("Local Network"), "{cause}");
        assert!(
            published.borrow().is_some(),
            "the names are still shown while it is on"
        );

        std::fs::write(dir.path().join("config.toml"), "lan = false\n").unwrap();
        let Some(state::Incoming::Plain(state::Msg::Health { check, .. })) = rx.recv().await else {
            panic!("turning it off is reported");
        };
        assert!(matches!(check, Check::TurnedOff { .. }), "{check:?}");
        assert!(network.lock().unwrap().announced.is_empty());
        assert!(published.borrow().is_none());
        drop(rx);
        task.abort();
        following.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn an_os_without_an_advertiser_says_so_and_listens_for_no_device() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("config.toml"), "lan = true\n").unwrap();
        let (core, mut rx) = mpsc::channel(4);
        let (publish, published) = watch::channel(None);
        let ca = tempfile::tempdir().unwrap();
        let (config, following) =
            crate::config::follow_every(dir.path().to_owned(), std::time::Duration::from_millis(20))
                .await
                .unwrap();
        let following = tokio::spawn(following);
        let task = tokio::spawn(run(Parts {
            config,
            routes: jiyu_proxy::routes::shared(table()),
            tld: crate::tld::Tld::default(),
            core,
            ca_dir: ca.path().join("never-made"),
            addrs: ["127.0.0.1:0".to_owned(), "127.0.0.1:0".to_owned()],
            advertiser: None,
            interfaces: || wifi(5),
            publish,
            dev_connections: jiyu_proxy::DevConnections::default(),
        }));
        let Some(state::Incoming::Plain(state::Msg::Health { item, check })) = rx.recv().await else {
            panic!("the first look reports");
        };
        assert_eq!(item, Item::Network);
        assert_eq!(
            check,
            Check::Failing {
                cause: UNSUPPORTED.to_owned()
            }
        );
        assert!(published.borrow().is_none(), "no name is shown as shared");
        assert!(
            !ca.path().join("never-made").exists(),
            "no CA for the network is made"
        );

        std::fs::write(dir.path().join("config.toml"), "lan = false\n").unwrap();
        let Some(state::Incoming::Plain(state::Msg::Health { check, .. })) = rx.recv().await else {
            panic!("turning it off is reported");
        };
        assert!(matches!(check, Check::TurnedOff { .. }), "{check:?}");
        drop(rx);
        task.abort();
        following.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn names_under_another_tld_are_shared_without_it() {
        let network = Arc::new(Mutex::new(Air::default()));
        let (core, mut rx) = mpsc::channel(4);
        let (publish, published) = watch::channel(None);
        let ca = tempfile::tempdir().unwrap();
        let (_config, config) = watch::channel(Arc::new(crate::config::Config {
            lan: true,
            ..crate::config::Config::default()
        }));
        let routes = [("main.shop.test".to_owned(), running(5173))];
        let task = tokio::spawn(run(Parts {
            config,
            routes: jiyu_proxy::routes::shared(routes.into_iter().collect()),
            tld: "test".parse().unwrap(),
            core,
            ca_dir: ca.path().to_owned(),
            addrs: ["127.0.0.1:0".to_owned(), "127.0.0.1:0".to_owned()],
            advertiser: Some(Box::new(Fake(network.clone()))),
            interfaces: || wifi(5),
            publish,
            dev_connections: jiyu_proxy::DevConnections::default(),
        }));
        rx.recv().await.expect("the first look reports");
        assert_eq!(names(&network.lock().unwrap().announced), ["main-shop.local"]);
        assert!(published.borrow().is_some());
        task.abort();
    }

    fn loopback() -> Vec<Interface> {
        vec![Interface {
            name: "lo".to_owned(),
            index: 1,
            addr: Ipv4Addr::LOCALHOST,
        }]
    }

    async fn first_line(addr: std::net::SocketAddr) -> Option<String> {
        let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        let _ = stream
            .write_all(b"GET / HTTP/1.1\r\nHost: main-shop.local\r\nConnection: close\r\n\r\n")
            .await;
        let mut answer = Vec::new();
        let _ = stream.read_to_end(&mut answer).await;
        let answer = String::from_utf8_lossy(&answer).into_owned();
        answer.lines().next().map(str::to_owned)
    }

    async fn closed_at_once(addr: std::net::SocketAddr) -> bool {
        let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        let mut byte = [0_u8; 1];
        matches!(
            tokio::time::timeout(std::time::Duration::from_millis(500), stream.read(&mut byte)).await,
            Ok(Ok(0) | Err(_))
        )
    }

    #[tokio::test]
    async fn the_shared_names_are_answered_only_on_the_addresses_they_are_announced_on() {
        let (serving, _dir) = serving().await;
        let [http, https] = [serving.local[0], serving.local[1]];
        assert_eq!(first_line(http).await, None, "before any interface is known");
        assert!(closed_at_once(https).await);

        serving.answer_on(&wifi(5));
        assert_eq!(
            first_line(http).await,
            None,
            "the loopback is not an interface the names are announced on"
        );
        assert!(closed_at_once(https).await);

        serving.answer_on(&loopback());
        assert_eq!(
            first_line(http).await.as_deref(),
            Some("HTTP/1.1 307 Temporary Redirect")
        );
        assert!(!closed_at_once(https).await, "the TLS handshake is waited for");
    }
}
