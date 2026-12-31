use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use jiyu_api::Servers;
use jiyu_core::rewrite::{Approved, ApprovedByHost};
use jiyu_core::unified::UnifiedOrigin;
use tokio::sync::watch;
use tokio::time::MissedTickBehavior;

use crate::approval::{Approvals, ApprovedProjectFile, Project, ProjectFile, Standing};

const EVERY: Duration = Duration::from_secs(3);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Settings {
    pub rewrites: Approved,
    pub unified_origin: Option<UnifiedOrigin>,
    pub intercept: BTreeSet<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub path: PathBuf,
    pub project: Project,
    pub asks_approval: bool,
    pub settings: Option<Settings>,
}

impl Settings {
    fn of(file: &ApprovedProjectFile) -> Self {
        let settings = file.settings();
        let unified = settings.unified_origin();
        Self {
            rewrites: settings.proxy(),
            unified_origin: unified.origin.is_some().then(|| unified.clone()),
            intercept: settings
                .intercept()
                .iter()
                .map(|domain| domain.trim().trim_end_matches('.').to_ascii_lowercase())
                .filter(|domain| !domain.is_empty())
                .collect(),
        }
    }
}

impl Config {
    fn of(file: ProjectFile, approvals: &Approvals) -> Self {
        let asks_approval = file.needs_approval();
        let path = file.path.clone();
        let project = file.project.clone();
        let settings = crate::approval::if_approved(approvals, file).map(|file| Settings::of(&file));
        Self {
            path,
            project,
            asks_approval,
            settings,
        }
    }

    pub fn standing(&self, approvals: &Approvals) -> Standing {
        approvals.standing(&self.project)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Configs {
    by_root: BTreeMap<PathBuf, Config>,
}

impl Configs {
    pub fn read(
        roots: impl IntoIterator<Item = PathBuf>,
        approvals: &Approvals,
        reader: impl Fn(&Path) -> Option<ProjectFile>,
    ) -> Self {
        let by_root = roots
            .into_iter()
            .filter_map(|root| {
                let config = Config::of(reader(&root)?, approvals);
                Some((root, config))
            })
            .collect();
        Self { by_root }
    }

    pub fn get(&self, root: &Path) -> Option<&Config> {
        self.by_root.get(root)
    }

    pub fn approved(&self, root: &Path, approvals: &Approvals) -> Option<&Settings> {
        self.get(root)
            .filter(|config| approvals.approves(&config.project))
            .and_then(|config| config.settings.as_ref())
    }
}

pub type Watched = watch::Receiver<Arc<Configs>>;

pub type Reader = Arc<dyn Fn(&Path) -> Option<ProjectFile> + Send + Sync>;

pub fn unread() -> Watched {
    watch::channel(Arc::new(Configs::default())).1
}

pub async fn follow(
    servers: watch::Receiver<Arc<Servers>>,
    approvals: watch::Receiver<Arc<Approvals>>,
) -> (Watched, impl Future<Output = ()> + Send + 'static) {
    follow_with(Arc::new(crate::approval::read), EVERY, servers, approvals).await
}

pub async fn follow_with(
    reader: Reader,
    every: Duration,
    mut servers: watch::Receiver<Arc<Servers>>,
    mut approvals: watch::Receiver<Arc<Approvals>>,
) -> (Watched, impl Future<Output = ()> + Send + 'static) {
    let mut watched_roots = roots(&servers.borrow_and_update(), &approvals.borrow_and_update());
    let approved = Arc::clone(&approvals.borrow());
    let first = read_off_the_runtime(Arc::clone(&reader), watched_roots.clone(), approved)
        .await
        .unwrap_or_default();
    let (publish, configs) = watch::channel(Arc::new(first));
    let following = async move {
        let mut tick = tokio::time::interval(every);
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        tick.tick().await;
        loop {
            tokio::select! {
                changed = servers.changed() => {
                    if changed.is_err() {
                        return;
                    }
                    let now = roots(&servers.borrow_and_update(), &approvals.borrow());
                    if now == watched_roots {
                        continue;
                    }
                    watched_roots = now;
                }
                changed = approvals.changed() => {
                    if changed.is_err() {
                        return;
                    }
                    watched_roots = roots(&servers.borrow(), &approvals.borrow_and_update());
                }
                _ = tick.tick() => {}
                () = publish.closed() => return,
            }
            let approved = Arc::clone(&approvals.borrow());
            if let Some(read) =
                read_off_the_runtime(Arc::clone(&reader), watched_roots.clone(), approved).await
            {
                publish.send_if_modified(|held| {
                    let changed = **held != read;
                    if changed {
                        *held = Arc::new(read);
                    }
                    changed
                });
            }
        }
    };
    (configs, following)
}

async fn read_off_the_runtime(
    reader: Reader,
    roots: BTreeSet<PathBuf>,
    approvals: Arc<Approvals>,
) -> Option<Configs> {
    match tokio::task::spawn_blocking(move || Configs::read(roots, &approvals, |root| reader(root))).await {
        Ok(configs) => Some(configs),
        Err(err) => {
            tracing::warn!(%err, "reading the project configs panicked; the last ones read stay in effect");
            None
        }
    }
}

fn roots(servers: &Servers, approvals: &Approvals) -> BTreeSet<PathBuf> {
    let running = servers.running.iter().map(|server| &server.place);
    let stopped = servers.stopped.iter().map(|name| &name.place);
    running
        .chain(stopped)
        .map(|place| PathBuf::from(place.root()))
        .chain(
            approvals
                .approvals
                .iter()
                .map(|approval| approval.project.root.clone()),
        )
        .collect()
}

pub async fn apply(
    proxy: Arc<jiyu_proxy::Proxy>,
    mut servers: watch::Receiver<Arc<Servers>>,
    mut configs: Watched,
    mut approvals: watch::Receiver<Arc<Approvals>>,
) {
    let mut applied = None;
    loop {
        let running = Arc::clone(&servers.borrow_and_update());
        let read = Arc::clone(&configs.borrow_and_update());
        let approved = Arc::clone(&approvals.borrow_and_update());
        let tables = (
            approved_by_host(&running, &read, &approved),
            unified_by_host(&running, &read, &approved),
        );
        if applied.as_ref() != Some(&tables) {
            proxy.set_approved(tables.0.clone());
            proxy.set_unified(tables.1.clone());
            applied = Some(tables);
        }
        tokio::select! {
            changed = servers.changed() => if changed.is_err() { return },
            changed = configs.changed() => if changed.is_err() { return },
            changed = approvals.changed() => if changed.is_err() { return },
        }
    }
}

pub fn approved_by_host(servers: &Servers, configs: &Configs, approvals: &Approvals) -> ApprovedByHost {
    let by_host = servers
        .running
        .iter()
        .filter_map(|server| {
            let settings = configs.approved(Path::new(server.place.root()), approvals)?;
            Some((server.host().to_owned(), settings.rewrites.clone()))
        })
        .collect::<BTreeMap<_, _>>();
    ApprovedByHost::new(by_host)
}

pub fn unified_by_host(
    servers: &Servers,
    configs: &Configs,
    approvals: &Approvals,
) -> HashMap<String, UnifiedOrigin> {
    servers
        .running
        .iter()
        .filter_map(|server| {
            let settings = configs.approved(Path::new(server.place.root()), approvals)?;
            let unified = settings.unified_origin.clone()?;
            Some((jiyu_core::proxy::origin_host(&server.url)?, unified))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::sync::{Condvar, Mutex};

    use jiyu_api::{Place, RunningServer};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    use super::*;

    fn running(url: &str, root: &Path) -> RunningServer {
        RunningServer {
            url: url.to_owned(),
            collides_with: None,
            branch_now: None,
            rejected: None,
            refused_upgrade: None,
            network_url: None,
            place: Place {
                worktree: Some(root.display().to_string()),
                repo: None,
                branch: None,
                dir: root.display().to_string(),
            },
            pid: 1,
            pids: vec![1],
            port: 5173,
            process_name: "node".to_owned(),
        }
    }

    fn read(servers: &Servers, approvals: &Approvals) -> Configs {
        Configs::read(roots(servers, approvals), approvals, crate::approval::read)
    }

    #[test]
    fn only_an_approved_config_reaches_the_names_of_its_worktree() {
        let shop = tempfile::tempdir().unwrap();
        let config = shop.path().join("jiyu.toml");
        std::fs::write(&config, "[cors]\nallow = [\"api\"]\n").unwrap();
        let blog = tempfile::tempdir().unwrap();
        let servers = Servers {
            running: vec![
                running("https://main.shop.localhost", shop.path()),
                running("https://api.main.shop.localhost", shop.path()),
                running("https://blog.localhost", blog.path()),
            ],
            ..Servers::default()
        };
        let mut approvals = Approvals::default();
        let configs = read(&servers, &approvals);
        assert_eq!(
            approved_by_host(&servers, &configs, &approvals),
            ApprovedByHost::default()
        );

        approvals.approve(crate::approval::read(shop.path()).unwrap().project, 1);
        let table = approved_by_host(&servers, &read(&servers, &approvals), &approvals);
        assert!(table.allows_cors("api.main.shop.localhost", "api"));
        assert!(table.allows_cors("main.shop.localhost", "api"));
        assert!(!table.allows_cors("blog.localhost", "api"));

        std::fs::write(&config, "[cors]\nallow = [\"api\", \"auth\"]\n").unwrap();
        assert_eq!(
            approved_by_host(&servers, &read(&servers, &approvals), &approvals),
            ApprovedByHost::default(),
            "changed since it was approved"
        );
    }

    #[test]
    fn an_unapproved_config_is_held_without_its_gated_settings() {
        let shop = tempfile::tempdir().unwrap();
        std::fs::write(shop.path().join("jiyu.toml"), "[cors]\nallow = [\"api\"]\n").unwrap();
        let servers = Servers {
            running: vec![running("https://shop.localhost", shop.path())],
            ..Servers::default()
        };
        let mut approvals = Approvals::default();
        let unapproved = read(&servers, &approvals);
        let held = unapproved.get(shop.path()).expect("a root with a name is read");
        assert!(held.asks_approval);
        assert_eq!(held.settings, None);

        approvals.approve(crate::approval::read(shop.path()).unwrap().project, 1);
        let approved = read(&servers, &approvals);
        let held = approved.get(shop.path()).unwrap();
        assert_eq!(held.settings.as_ref().unwrap().rewrites.allow_cors, ["api"]);

        assert_eq!(
            approved.approved(shop.path(), &Approvals::default()),
            None,
            "a withdrawn approval turns it off before the next read"
        );
    }

    #[test]
    fn only_an_approved_config_converts_and_an_edit_turns_it_off() {
        let dir = tempfile::tempdir().unwrap();
        let (main, fix) = (dir.path().join("main"), dir.path().join("fix"));
        let config = "[unified_origin]\norigin = \"http://localhost:3000\"\npaths = [\"/api\"]\n";
        for root in [&main, &fix] {
            std::fs::create_dir(root).unwrap();
            std::fs::write(root.join("jiyu.toml"), config).unwrap();
        }
        let servers = Servers {
            running: vec![
                running("https://main.shop.localhost", &main),
                running("https://api.main.shop.localhost", &main),
                running("https://fix.shop.localhost", &fix),
            ],
            ..Servers::default()
        };
        let mut approvals = Approvals::default();
        let configs = read(&servers, &approvals);
        assert!(
            unified_by_host(&servers, &configs, &approvals).is_empty(),
            "nothing is approved yet"
        );

        approvals.approve(crate::approval::read(&main).unwrap().project, 1);
        let mut hosts: Vec<String> = unified_by_host(&servers, &read(&servers, &approvals), &approvals)
            .into_keys()
            .collect();
        hosts.sort();
        assert_eq!(
            hosts,
            ["api.main.shop.localhost", "main.shop.localhost"],
            "every name of the approved worktree, and none of the other"
        );

        std::fs::write(main.join("jiyu.toml"), format!("{config}# edited\n")).unwrap();
        assert!(
            unified_by_host(&servers, &read(&servers, &approvals), &approvals).is_empty(),
            "and turns it off"
        );
    }

    #[test]
    fn the_roots_read_are_those_with_names_and_those_approved() {
        let stopped = |dir: &str| jiyu_api::StoppedName {
            url: String::new(),
            place: Place {
                worktree: None,
                repo: None,
                branch: None,
                dir: dir.into(),
            },
            last_used: 0,
        };
        let servers = Servers {
            running: vec![running("https://shop.localhost", Path::new("/src/shop"))],
            stopped: vec![stopped("/src/blog")],
            ..Servers::default()
        };
        let mut approvals = Approvals::default();
        approvals.approve(
            Project {
                root: "/src/docs".into(),
                repository: None,
                digest: "a".into(),
            },
            1,
        );
        assert_eq!(
            roots(&servers, &approvals),
            BTreeSet::from([
                PathBuf::from("/src/blog"),
                PathBuf::from("/src/docs"),
                PathBuf::from("/src/shop"),
            ])
        );
    }

    #[tokio::test]
    async fn a_new_root_is_read_at_once_and_an_edit_at_the_next_tick() {
        let shop = tempfile::tempdir().unwrap();
        let config = shop.path().join("jiyu.toml");
        std::fs::write(&config, "[cors]\nallow = [\"api\"]\n").unwrap();
        let (_approved, approvals) = watch::channel(Arc::new(Approvals::default()));
        let (servers_now, servers) = watch::channel(Arc::new(Servers::default()));
        let (mut configs, following) = follow_with(
            Arc::new(crate::approval::read),
            Duration::from_millis(20),
            servers,
            approvals,
        )
        .await;
        tokio::spawn(following);
        assert_eq!(**configs.borrow(), Configs::default());

        servers_now.send_replace(Arc::new(Servers {
            running: vec![running("https://shop.localhost", shop.path())],
            ..Servers::default()
        }));
        let digest_of = |configs: &Configs| {
            configs
                .get(shop.path())
                .map(|config| config.project.digest.clone())
        };
        let first = crate::approval::read(shop.path()).unwrap().project.digest;
        tokio::time::timeout(
            Duration::from_secs(10),
            configs.wait_for(|read| digest_of(read).as_ref() == Some(&first)),
        )
        .await
        .expect("a root that came with a name is read")
        .unwrap();

        std::fs::write(&config, "[cors]\nallow = [\"api\", \"auth\"]\n").unwrap();
        let edited = crate::approval::read(shop.path()).unwrap().project.digest;
        tokio::time::timeout(
            Duration::from_secs(10),
            configs.wait_for(|read| digest_of(read).as_ref() == Some(&edited)),
        )
        .await
        .expect("the edit is read again on the timer")
        .unwrap();
    }

    #[derive(Default)]
    struct Gate {
        shut: Mutex<bool>,
        opened: Condvar,
        waiting: Mutex<Option<watch::Sender<bool>>>,
    }

    impl Gate {
        fn pass(&self) {
            let mut shut = self.shut.lock().unwrap();
            if *shut && let Some(waiting) = self.waiting.lock().unwrap().as_ref() {
                waiting.send_replace(true);
            }
            while *shut {
                shut = self.opened.wait(shut).unwrap();
            }
        }

        fn set(&self, shut: bool) {
            *self.shut.lock().unwrap() = shut;
            self.opened.notify_all();
        }
    }

    async fn connect_through(proxy: &str, target: &str) -> String {
        let mut stream = TcpStream::connect(proxy).await.unwrap();
        stream
            .write_all(format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\r\n").as_bytes())
            .await
            .unwrap();
        let mut answer = Vec::new();
        let mut buf = [0; 512];
        while !answer.windows(4).any(|w| w == b"\r\n\r\n") {
            let n = stream.read(&mut buf).await.unwrap();
            assert_ne!(n, 0, "the interception port closed without answering");
            answer.extend_from_slice(&buf[..n]);
        }
        String::from_utf8_lossy(&answer).into_owned()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_servers_and_a_connect_are_answered_while_reading_a_config_hangs() {
        let shop = tempfile::tempdir().unwrap();
        std::fs::write(
            shop.path().join("jiyu.toml"),
            "intercept = [\"api.dev.example.com\"]\n",
        )
        .unwrap();
        let gate = Arc::new(Gate::default());
        let (waiting, mut hung) = watch::channel(false);
        *gate.waiting.lock().unwrap() = Some(waiting);
        let reader: Reader = Arc::new({
            let gate = Arc::clone(&gate);
            move |root| {
                gate.pass();
                crate::approval::read(root)
            }
        });
        let (approved, approvals) = watch::channel(Arc::new(Approvals::default()));
        let (_servers_now, servers) = watch::channel(Arc::new(Servers {
            running: vec![running("https://shop.localhost", shop.path())],
            ..Servers::default()
        }));
        let (configs, following) = follow_with(reader, EVERY, servers.clone(), approvals.clone()).await;
        tokio::spawn(following);
        assert!(
            configs.borrow().get(shop.path()).is_some(),
            "read once while reading was quick"
        );

        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("run/jiyu.sock");
        let control = super::super::ControlServer::bind(&socket).await.unwrap();
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let serving = tokio::spawn(control.serve(
            super::super::Api {
                servers: servers.clone(),
                approvals: approvals.clone(),
                configs: configs.clone(),
                ..super::super::Api::empty()
            },
            async {
                let _ = stopped.await;
            },
        ));

        let mut listener = Some(TcpListener::bind("127.0.0.1:0").await.unwrap());
        let (core, _rows) = tokio::sync::mpsc::channel(4);
        let (publish, mut published) = watch::channel(None);
        let ca = tempfile::tempdir().unwrap();
        tokio::spawn(super::super::intercept::run(super::super::intercept::Parts {
            proxy: super::super::reserve::no_proxy(),
            servers,
            approvals,
            configs,
            core,
            ca_dir: ca.path().to_owned(),
            take: Box::new(move || {
                listener
                    .take()
                    .ok_or_else(|| io::Error::from(io::ErrorKind::AddrInUse))
            }),
            publish,
        }));
        let proxy = published
            .wait_for(Option::is_some)
            .await
            .unwrap()
            .clone()
            .unwrap();
        let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target = upstream.local_addr().unwrap().to_string();

        gate.set(true);
        let mut approving = Approvals::default();
        approving.approve(crate::approval::read(shop.path()).unwrap().project, 1);
        approved.send_replace(Arc::new(approving));
        hung.wait_for(|hung| *hung).await.unwrap();

        let promptly = Duration::from_secs(5);
        let servers = tokio::time::timeout(promptly, crate::client::servers(&socket))
            .await
            .expect("the list of servers is answered while a config read hangs")
            .unwrap();
        assert_eq!(servers.running.len(), 1);
        let answer = tokio::time::timeout(promptly, connect_through(&proxy, &target))
            .await
            .expect("a CONNECT is answered while a config read hangs");
        assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");

        gate.set(false);
        stop.send(()).unwrap();
        serving.await.unwrap().unwrap();
    }
}
