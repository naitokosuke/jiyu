use std::collections::BTreeSet;
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use jiyu_api::Servers;
use jiyu_core::health::{Check, Item};
use tokio::net::{TcpListener, TcpSocket};
use tokio::sync::{mpsc, watch};

use super::projects::{Configs, Watched};
use super::state;
use crate::approval::Approvals;

pub struct Parts {
    pub proxy: Arc<jiyu_proxy::Proxy>,
    pub servers: watch::Receiver<Arc<Servers>>,
    pub approvals: watch::Receiver<Arc<Approvals>>,
    pub configs: Watched,
    pub core: mpsc::Sender<state::Incoming>,
    pub ca_dir: PathBuf,
    pub take: Box<dyn FnMut() -> io::Result<TcpListener> + Send>,
    pub publish: watch::Sender<Option<String>>,
}

pub async fn run(mut parts: Parts) {
    let mut tick = tokio::time::interval(super::health::every(Item::Interception));
    let mut reported: Option<Check> = None;
    let listener = loop {
        tick.tick().await;
        let err = match (parts.take)() {
            Ok(listener) => break listener,
            Err(err) => err,
        };
        let servers = Arc::clone(&parts.servers.borrow());
        let configs = Arc::clone(&parts.configs.borrow());
        let approvals = Arc::clone(&parts.approvals.borrow());
        let declared = !targets(roots(&servers), &configs, &approvals).is_empty();
        let said = cause(&err);
        let check = jiyu_core::health::interception_held(said.clone(), declared);
        if reported.as_ref() != Some(&check) {
            tracing::warn!(
                port = crate::browser::PORT,
                %err,
                declared,
                "{said}; `jiyu doctor` names what holds the port, and jiyu takes it once it is free"
            );
            if !super::health::send(&parts.core, Item::Interception, check.clone()).await {
                return;
            }
            reported = Some(check);
        }
    };
    let addr = listener
        .local_addr()
        .map_or_else(|_| crate::browser::proxy_addr(), |addr| addr.to_string());
    tracing::info!(%addr, "listening for the browser `jiyu browser` starts");
    let targets = Targets {
        servers: parts.servers,
        configs: parts.configs,
        approvals: parts.approvals,
    };
    parts.publish.send_replace(Some(addr));
    super::health::send(&parts.core, Item::Interception, Check::Ok).await;
    jiyu_proxy::serve_intercept(
        listener,
        parts.proxy,
        jiyu_proxy::Intercept {
            is_target: Box::new(move |host| targets.contains(host)),
            ca_dir: parts.ca_dir,
            upstream_roots: Arc::new(jiyu_platform::trust::system_certificates),
            is_own_client: client_check(),
        },
    )
    .await;
}

fn client_check() -> jiyu_proxy::owner::OwnerCheck {
    let owners = jiyu_platform::listen::ClientOwners::default();
    Arc::new(move |local, peer| owners.is_this_user(local, peer))
}

pub fn bind() -> io::Result<TcpListener> {
    let socket = TcpSocket::new_v4()?;
    socket.set_reuseaddr(true)?;
    socket.bind(SocketAddr::from((Ipv4Addr::LOCALHOST, crate::browser::PORT)))?;
    socket.listen(1024)
}

fn cause(err: &io::Error) -> String {
    let port = crate::browser::PORT;
    let lost = "so the browser `jiyu browser` starts has no way through jiyu and nothing is intercepted";
    if err.kind() == io::ErrorKind::AddrInUse {
        format!("port {port} is held by another program, {lost}")
    } else {
        format!("listening on port {port} failed ({err}), {lost}")
    }
}

struct Targets {
    servers: watch::Receiver<Arc<Servers>>,
    configs: Watched,
    approvals: watch::Receiver<Arc<Approvals>>,
}

impl Targets {
    fn contains(&self, host: &str) -> bool {
        let servers = Arc::clone(&self.servers.borrow());
        let configs = Arc::clone(&self.configs.borrow());
        let approvals = Arc::clone(&self.approvals.borrow());
        roots(&servers).into_iter().any(|root| {
            configs
                .approved(root, &approvals)
                .is_some_and(|settings| settings.intercept.contains(host))
        })
    }
}

fn roots(servers: &Servers) -> BTreeSet<&Path> {
    let running = servers.running.iter().map(|server| &server.place);
    let stopped = servers.stopped.iter().map(|name| &name.place);
    running
        .chain(stopped)
        .map(|place| Path::new(place.root()))
        .collect()
}

pub fn targets<'a>(
    roots: impl IntoIterator<Item = &'a Path>,
    configs: &Configs,
    approvals: &Approvals,
) -> BTreeSet<String> {
    roots
        .into_iter()
        .filter_map(|root| configs.approved(root, approvals))
        .flat_map(|settings| settings.intercept.iter().cloned())
        .collect()
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::time::Duration;

    use super::*;

    fn project(text: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("jiyu.toml"), text).unwrap();
        dir
    }

    fn read<'a>(roots: impl IntoIterator<Item = &'a Path>, approvals: &Approvals) -> Configs {
        Configs::read(
            roots.into_iter().map(Path::to_path_buf),
            approvals,
            crate::approval::read,
        )
    }

    fn approve(approvals: &mut Approvals, root: &Path) {
        let file = crate::approval::read(root).unwrap();
        approvals.approve(file.project, 1);
    }

    async fn next_row(rows: &mut mpsc::Receiver<state::Incoming>) -> Check {
        let Some(state::Incoming::Plain(state::Msg::Health { item, check })) = rows.recv().await else {
            panic!("a row for the table");
        };
        assert_eq!(item, Item::Interception);
        check
    }

    fn named_from(root: &Path) -> Servers {
        Servers {
            stopped: vec![jiyu_api::StoppedName {
                url: String::new(),
                place: jiyu_api::Place {
                    worktree: None,
                    repo: None,
                    branch: None,
                    dir: root.to_string_lossy().into_owned(),
                },
                last_used: 0,
            }],
            ..Servers::default()
        }
    }

    #[test]
    fn a_host_is_a_target_only_while_an_approved_project_in_use_declares_it() {
        let shop = project("intercept = [\"api.dev.example.com\"]\n");
        let mut approvals = Approvals::default();
        approve(&mut approvals, shop.path());
        let (in_use, servers) = watch::channel(Arc::new(named_from(shop.path())));
        let (_read, configs) = watch::channel(Arc::new(read([shop.path()], &approvals)));
        let (approved, approvals) = watch::channel(Arc::new(approvals));
        let targets = Targets {
            servers,
            configs,
            approvals,
        };
        assert!(targets.contains("api.dev.example.com"));
        assert!(!targets.contains("www.example.com"));

        let given = approved.send_replace(Arc::default());
        assert!(!targets.contains("api.dev.example.com"), "approved no more");
        approved.send_replace(given);
        assert!(targets.contains("api.dev.example.com"));

        in_use.send_replace(Arc::default());
        assert!(
            !targets.contains("api.dev.example.com"),
            "no server of the project is named"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_held_port_is_a_row_while_a_domain_is_declared_and_is_taken_once_free() {
        let shop = project("intercept = [\"api.dev.example.com\"]\n");
        let mut approvals = Approvals::default();
        approve(&mut approvals, shop.path());
        let (approved, approvals) = watch::channel(Arc::new(approvals));
        let (_read, configs) = watch::channel(Arc::new(read([shop.path()], &approvals.borrow())));
        let (_servers, servers) = watch::channel(Arc::new(named_from(shop.path())));
        let freed: Arc<Mutex<Option<TcpListener>>> = Arc::default();
        let (core, mut rows) = mpsc::channel(4);
        let (publish, published) = watch::channel(None);
        let ca = tempfile::tempdir().unwrap();
        let mut running = tokio::spawn(run(Parts {
            proxy: super::super::reserve::no_proxy(),
            servers,
            approvals,
            configs,
            core,
            ca_dir: ca.path().to_owned(),
            take: Box::new({
                let freed = Arc::clone(&freed);
                move || {
                    let free = freed.lock().unwrap().take();
                    free.ok_or_else(|| io::Error::from(io::ErrorKind::AddrInUse))
                }
            }),
            publish,
        }));

        let Check::Failing { cause } = next_row(&mut rows).await else {
            panic!("an approved config declares a domain, so the held port costs it");
        };
        assert!(cause.contains("port 8481 is held by another program"), "{cause}");

        approved.send_replace(Arc::new(Approvals::default()));
        assert!(
            matches!(next_row(&mut rows).await, Check::TurnedOff { .. }),
            "nothing is declared, so nothing is lost"
        );
        assert_eq!(
            *published.borrow(),
            None,
            "`jiyu browser` is not pointed anywhere"
        );

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        *freed.lock().unwrap() = Some(listener);
        assert_eq!(next_row(&mut rows).await, Check::Ok, "taken at the next check");
        assert_eq!(published.borrow().as_deref(), Some(addr.as_str()));
        assert!(
            tokio::time::timeout(Duration::from_secs(60), &mut running)
                .await
                .is_err(),
            "the task goes on serving the port it took"
        );
    }

    #[test]
    fn declaring_a_domain_is_what_approving_turns_on() {
        let shop = project("intercept = [\"api.dev.example.com\"]\n");
        let file = crate::approval::read(shop.path()).unwrap();
        assert!(file.needs_approval());
    }

    #[test]
    fn only_an_approved_config_declares_domains_and_only_as_approved() {
        let shop = project("intercept = [\"API.dev.example.com.\"]\n");
        let blog = project("intercept = [\"auth.example.org\"]\n");
        let mut approvals = Approvals::default();
        let roots = [shop.path(), blog.path()];
        assert!(
            targets(roots, &read(roots, &approvals), &approvals).is_empty(),
            "nothing is approved yet"
        );

        approve(&mut approvals, shop.path());
        assert_eq!(
            targets(roots, &read(roots, &approvals), &approvals),
            BTreeSet::from(["api.dev.example.com".to_owned()])
        );

        std::fs::write(
            shop.path().join("jiyu.toml"),
            "intercept = [\"api.dev.example.com\", \"evil.example\"]\n",
        )
        .unwrap();
        assert!(
            targets(roots, &read(roots, &approvals), &approvals).is_empty(),
            "a config changed since it was approved declares nothing"
        );
    }

    #[test]
    fn a_project_counts_by_its_worktree_and_while_its_dev_server_is_stopped() {
        let stopped = |dir: &str, worktree: Option<&str>| jiyu_api::StoppedName {
            url: String::new(),
            place: jiyu_api::Place {
                worktree: worktree.map(Into::into),
                repo: None,
                branch: None,
                dir: dir.into(),
            },
            last_used: 0,
        };
        let servers = Servers {
            stopped: vec![
                stopped("/src/shop/web", Some("/src/shop")),
                stopped("/src/shop/api", Some("/src/shop")),
                stopped("/src/blog", None),
            ],
            ..Servers::default()
        };
        assert_eq!(
            roots(&servers),
            BTreeSet::from([Path::new("/src/blog"), Path::new("/src/shop")])
        );
    }
}
