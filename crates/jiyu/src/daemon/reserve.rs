//! Holding the port a project's unified origin names (ADR 0008).
//!
//! The number is held so that no dev server takes it: one that did would
//! serve the browser directly, with no header of jiyu's on the path, and
//! the rewrite the project asked for would silently not apply. Both
//! loopbacks are taken, because a browser that resolved `localhost` the
//! other way would otherwise reach the dev server after all.
//!
//! Taken at the daemon's start, and held until it stops — as the fallback
//! ports are (`crate::config`). A declaration added to the config later is
//! taken at the next start. A port something else was listening on is left
//! to it until the user runs `jiyu port --take` ([`Reservations::take`]).

use std::collections::BTreeMap;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use jiyu_api::Taking;
use jiyu_core::reserve::{Declaration, declared};
use jiyu_core::view::{Holder, ReservedPort, Standing};
use jiyu_platform::listen::ListeningSocket;
use tokio::net::TcpListener;
use tokio::sync::watch;

/// How long a process asked to stop has to let go of the port. A dev server
/// that is still listening after this is left running, not killed: the user
/// agreed to ask it to stop, and nothing more.
const STOP_WAIT: Duration = Duration::from_secs(5);

/// The declared ports and what became of each, shared by the control API,
/// which shows and changes them, and the detector, which gives no URL on a
/// port jiyu holds.
#[derive(Clone)]
pub struct Reservations {
    rows: watch::Sender<Vec<ReservedPort>>,
    /// The proxy whose requests start the logins whose answers a held port
    /// receives (ADR 0020).
    proxy: Arc<jiyu_proxy::Proxy>,
    list: List,
}

impl Default for Reservations {
    fn default() -> Self {
        Self::new(Vec::new(), no_proxy())
    }
}

/// A proxy with no names, for a daemon part that serves none.
pub fn no_proxy() -> Arc<jiyu_proxy::Proxy> {
    Arc::new(jiyu_proxy::Proxy::new(jiyu_proxy::routes::shared(
        jiyu_proxy::Routes::default(),
    )))
}

const LOST_DECLARATION: &str = "two projects declare this unified origin and only the one declared first is given it; give the other another port in its approved project config's `[unified_origin] origin` or `[projects.<name>.rewrite] origin` in your own config, whichever declares it";

impl Reservations {
    pub fn new(rows: Vec<ReservedPort>, proxy: Arc<jiyu_proxy::Proxy>) -> Self {
        Self {
            rows: watch::Sender::new(rows),
            proxy,
            list: system(),
        }
    }

    #[cfg(test)]
    fn listing(mut self, list: List) -> Self {
        self.list = list;
        self
    }

    async fn listens(&self, port: u16, pid: u32) -> bool {
        listed(&self.list)
            .await
            .is_ok_and(|sockets| listens(port, pid, &sockets))
    }

    pub fn rows(&self) -> Vec<ReservedPort> {
        self.rows.borrow().clone()
    }

    /// The rows with whoever has each port jiyu does not hold looked up
    /// again, as `jiyu port`, `jiyu ls` and `jiyu doctor` ask: the process
    /// recorded at the start may have exited or been replaced since. Read
    /// on request, which is not a poll (requirements: UI の分離), and only
    /// read: a port found free is still not taken without `--take`.
    pub async fn now(&self) -> Vec<ReservedPort> {
        let mut rows = self.rows();
        let taken = |row: &ReservedPort| matches!(row.standing, Standing::Taken { .. });
        if !rows.iter().any(taken) {
            return rows;
        }
        let listed = listed(&self.list).await;
        for row in rows.iter_mut().filter(|row| taken(row)) {
            row.standing = standing(&listed, row.port, &loopbacks(row.port)).await;
        }
        rows
    }

    pub fn subscribe(&self) -> watch::Receiver<Vec<ReservedPort>> {
        self.rows.subscribe()
    }

    /// `jiyu port --take`: holds a declared port that jiyu does not.
    ///
    /// A port nothing listens on is taken at once, since no one's traffic
    /// goes with it. One a process listens on is taken only when `stop`
    /// names that process: the user was shown its pid and name and agreed
    /// to stop it (requirements: 予約ポート). It is sent SIGTERM, as a dev
    /// server stopped with Ctrl+C would be, and never SIGKILL.
    pub async fn take(&self, port: u16, stop: Option<u32>) -> Taking {
        let Some(row) = self
            .rows()
            .iter()
            .find(|row| row.port == port && !matches!(row.standing, Standing::Lost { .. }))
            .cloned()
        else {
            return Taking::Undeclared;
        };
        if row.standing == Standing::Held {
            return Taking::Held;
        }
        if let Some(pid) = stop
            && pid != std::process::id()
            && self.listens(port, pid).await
        {
            tracing::info!(port, pid, project = %row.project, "stopping the holder of a reserved port, as the user agreed");
            if let Err(err) = jiyu_platform::service::terminate(pid) {
                tracing::warn!(port, pid, %err, "the holder of a reserved port could not be asked to stop");
            }
            let deadline = tokio::time::Instant::now() + STOP_WAIT;
            while self.listens(port, pid).await && tokio::time::Instant::now() < deadline {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
        let (standing, taking) = match claim(&self.list, port).await {
            Ok(listeners) => {
                self.serve(listeners, port, &row.project);
                (Standing::Held, Taking::Held)
            }
            Err(by) => (Standing::Taken { by: by.clone() }, Taking::InUse { by }),
        };
        self.rows.send_modify(|rows| {
            for kept in rows.iter_mut() {
                if kept.port == port && kept.project == row.project {
                    kept.standing = standing.clone();
                }
            }
        });
        taking
    }

    fn serve(&self, listeners: Vec<TcpListener>, port: u16, project: &str) {
        for listener in listeners {
            tokio::spawn(jiyu_proxy::serve_reserved(
                listener,
                self.proxy.clone(),
                port,
                project.to_owned(),
            ));
        }
        tracing::info!(port, %project, "holding the port of this project's unified origin");
    }
}

/// The ports jiyu answers on, with the project each is held for. A listener
/// on one of them gets no URL, and nothing but a port actually held may
/// take a URL away (`jiyu_core::judge`).
pub fn held(rows: &[ReservedPort]) -> BTreeMap<u16, String> {
    rows.iter()
        .filter(|row| row.standing == Standing::Held)
        .map(|row| (row.port, row.project.clone()))
        .collect()
}

/// Takes every port the settings and the approved project configs declare
/// that nothing listens on.
pub async fn take(
    config: &crate::config::Config,
    configs: &super::projects::Configs,
    approvals: &crate::approval::Approvals,
    proxy: &Arc<jiyu_proxy::Proxy>,
) -> Reservations {
    let reservations = Reservations::new(Vec::new(), proxy.clone());
    reservations
        .add(declarations(config, configs, approvals).await)
        .await;
    reservations
}

/// Takes the ports a project approved while the daemon runs declares, so
/// that no dev server started after `jiyu setup` takes one first. A port
/// stays held once taken, as it does for a config edited later: holding
/// it takes nothing from anyone.
pub async fn follow(
    reservations: Reservations,
    mut config: crate::config::Watched,
    mut configs: super::projects::Watched,
    mut approvals: watch::Receiver<Arc<crate::approval::Approvals>>,
) {
    loop {
        tokio::select! {
            changed = approvals.changed() => {
                if changed.is_err() {
                    return;
                }
            }
            changed = configs.changed() => {
                if changed.is_err() {
                    return;
                }
            }
            Ok(()) = config.changed() => {}
        }
        let approved = Arc::clone(&approvals.borrow_and_update());
        let read = Arc::clone(&configs.borrow_and_update());
        let settings = Arc::clone(&config.borrow_and_update());
        reservations
            .add(declarations(&settings, &read, &approved).await)
            .await;
    }
}

/// The user's own declarations first, then the approved project configs in
/// the order they were approved (requirements: 予約ポート).
async fn declarations(
    config: &crate::config::Config,
    configs: &super::projects::Configs,
    approvals: &crate::approval::Approvals,
) -> Vec<Declaration> {
    let own: Vec<(String, String)> = jiyu_core::reserve::own(&config.rewrites()).collect();
    let mut by_time: Vec<_> = approvals.approvals.iter().collect();
    by_time.sort_by_key(|approval| approval.at);
    let origins: Vec<(std::path::PathBuf, String)> = by_time
        .into_iter()
        .filter_map(|approval| {
            let root = &approval.project.root;
            let settings = configs.approved(root, approvals)?;
            let origin = settings.unified_origin.as_ref()?.origin.clone()?;
            Some((root.clone(), origin))
        })
        .collect();
    let approved = tokio::task::spawn_blocking(move || {
        origins
            .into_iter()
            .map(|(root, origin)| (project_name(&root), origin))
            .collect::<Vec<_>>()
    })
    .await
    .unwrap_or_default();
    declared(own.into_iter().chain(approved))
}

/// The last label of the names the project's dev servers get (ADR 0017),
/// which is what the settings call a project.
fn project_name(root: &std::path::Path) -> String {
    jiyu_detect::git::place(root)
        .origin
        .base_name()
        .labels()
        .last()
        .cloned()
        .unwrap_or_default()
}

impl Reservations {
    async fn add(&self, declarations: Vec<Declaration>) {
        for Declaration {
            port,
            project,
            lost_to,
        } in declarations
        {
            let rows = self.rows();
            if rows.iter().any(|row| row.port == port && row.project == project) {
                continue;
            }
            let holder = lost_to.or_else(|| {
                rows.iter()
                    .find(|row| row.port == port && !matches!(row.standing, Standing::Lost { .. }))
                    .map(|row| row.project.clone())
            });
            let standing = if let Some(to) = holder {
                tracing::warn!(
                    port,
                    %project,
                    holder = %to,
                    "{LOST_DECLARATION}"
                );
                Standing::Lost { to }
            } else {
                match claim(&self.list, port).await {
                    Ok(listeners) => {
                        self.serve(listeners, port, &project);
                        Standing::Held
                    }
                    Err(by) => {
                        tracing::warn!(
                            port,
                            %project,
                            pid = by.as_ref().map(|h| h.pid),
                            "the port of this project's unified origin is taken; jiyu is not taking it until `jiyu port --take {port}` says to"
                        );
                        Standing::Taken { by }
                    }
                }
            };
            self.rows.send_modify(|rows| {
                rows.push(ReservedPort {
                    port,
                    project,
                    standing,
                });
            });
        }
    }
}

/// Binds the port unless a process is listening on it, and says who is.
///
/// Looked for before binding, not only when the bind fails: macOS lets
/// jiyu's loopback bind sit beside a dev server listening on every
/// interface (Node sets `SO_REUSEADDR`), and then every loopback connection
/// meant for that server would reach jiyu instead — taking its traffic
/// without the user's word (ADR 0008).
async fn claim(list: &List, port: u16) -> Result<Vec<TcpListener>, Option<Holder>> {
    let sockets = match listed(list).await {
        Ok(sockets) => sockets,
        Err(err) => {
            tracing::warn!(port, %err, "the listeners could not be listed; jiyu is not taking a port it could not check");
            return Err(None);
        }
    };
    if let Some(by) = holder(port, &sockets) {
        return Err(Some(by));
    }
    match bind(port).await {
        Ok(listeners) => Ok(listeners),
        Err(_) => Err(listed(list).await.ok().and_then(|sockets| holder(port, &sockets))),
    }
}

async fn bind(port: u16) -> std::io::Result<Vec<TcpListener>> {
    let mut listeners = Vec::new();
    for addr in loopbacks(port) {
        match TcpListener::bind(addr).await {
            Ok(listener) => listeners.push(listener),
            Err(err) if addr.is_ipv6() && no_ipv6_loopback(&err) => {
                tracing::debug!(port, %err, "this machine has no ::1, so the port is held on 127.0.0.1 alone");
            }
            Err(err) => return Err(err),
        }
    }
    Ok(listeners)
}

fn no_ipv6_loopback(err: &std::io::Error) -> bool {
    matches!(err.raw_os_error(), Some(libc::EAFNOSUPPORT | libc::EADDRNOTAVAIL))
}

fn loopbacks(port: u16) -> [SocketAddr; 2] {
    [
        SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
        SocketAddr::from((Ipv6Addr::LOCALHOST, port)),
    ]
}

/// Who has a port jiyu does not, looked up when asked: whoever had it
/// before may have exited or been replaced since. `addrs` are where to
/// connect to tell another user's process, which is not listed but
/// answers, from a port nothing holds.
pub async fn held_now(port: u16, addrs: &[SocketAddr]) -> Standing {
    standing(&listed(&system()).await, port, addrs).await
}

async fn standing(listed: &Listed, port: u16, addrs: &[SocketAddr]) -> Standing {
    let sockets = match listed {
        Ok(sockets) => sockets,
        Err(err) => {
            tracing::warn!(port, %err, "the listeners could not be listed; whoever has this port is not known");
            return Standing::Taken { by: None };
        }
    };
    match holder(port, sockets) {
        Some(by) => Standing::Taken { by: Some(by) },
        None if super::retake::nothing_listens(addrs).await => Standing::Free,
        None => Standing::Taken { by: None },
    }
}

/// Who has it instead. `None` for a process of another user, whose
/// sockets macOS says nothing about without privilege, which is why the
/// report says "could not see" rather than "nobody".
fn holder(port: u16, sockets: &[ListeningSocket]) -> Option<Holder> {
    listening(port, sockets).next().map(|socket| Holder {
        pid: socket.pid,
        process_name: crate::doctor::ports::program(socket),
    })
}

/// Whether `pid` is among the processes on the port, which may be several:
/// a server that reloads by forking shares its socket with its workers.
fn listens(port: u16, pid: u32, sockets: &[ListeningSocket]) -> bool {
    listening(port, sockets).any(|socket| socket.pid == pid)
}

fn listening(port: u16, sockets: &[ListeningSocket]) -> impl Iterator<Item = &ListeningSocket> {
    sockets.iter().filter(move |socket| {
        socket.addr.port() == port && (socket.addr.ip().is_loopback() || socket.addr.ip().is_unspecified())
    })
}

type Listed = Result<Vec<ListeningSocket>, String>;

type List = Arc<dyn Fn() -> Listed + Send + Sync>;

fn system() -> List {
    Arc::new(|| jiyu_platform::listen::listening_tcp().map_err(|err| err.to_string()))
}

async fn listed(list: &List) -> Listed {
    let list = Arc::clone(list);
    tokio::task::spawn_blocking(move || list())
        .await
        .unwrap_or_else(|err| Err(err.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::IpAddr;

    #[test]
    fn a_lost_declaration_points_to_both_places_a_unified_origin_is_declared() {
        assert!(LOST_DECLARATION.contains("approved project config's `[unified_origin] origin`"));
        assert!(LOST_DECLARATION.contains("`[projects.<name>.rewrite] origin` in your own config"));
        assert!(!LOST_DECLARATION.contains("holds it"));
    }

    #[test]
    fn only_a_missing_ipv6_loopback_lets_one_loopback_stand_for_both() {
        for errno in [libc::EAFNOSUPPORT, libc::EADDRNOTAVAIL] {
            assert!(no_ipv6_loopback(&std::io::Error::from_raw_os_error(errno)));
        }
        for errno in [libc::EADDRINUSE, libc::EACCES] {
            assert!(!no_ipv6_loopback(&std::io::Error::from_raw_os_error(errno)));
        }
        assert!(!no_ipv6_loopback(&std::io::Error::other("no errno")));
    }

    #[tokio::test]
    async fn both_loopbacks_are_held_where_there_are_two_and_one_where_there_is_one() {
        let ipv6 = match std::net::TcpListener::bind((Ipv6Addr::LOCALHOST, 0)) {
            Ok(_) => true,
            Err(err) if no_ipv6_loopback(&err) => false,
            Err(err) => panic!("binding ::1 failed in another way: {err}"),
        };
        let mut attempts = 0;
        let (port, held) = loop {
            attempts += 1;
            let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
                .await
                .unwrap()
                .local_addr()
                .unwrap()
                .port();
            match bind(port).await {
                Err(err) if err.kind() == std::io::ErrorKind::AddrInUse && attempts < 50 => {}
                held => break (port, held.unwrap()),
            }
        };
        let addrs: Vec<SocketAddr> = held.iter().map(|l| l.local_addr().unwrap()).collect();
        assert_eq!(addrs[0], SocketAddr::from((Ipv4Addr::LOCALHOST, port)));
        assert_eq!(addrs.len(), if ipv6 { 2 } else { 1 }, "{addrs:?}");
    }

    #[tokio::test]
    async fn a_port_already_taken_is_left_where_it_is() {
        let other = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = other.local_addr().unwrap().port();
        let err = bind(port).await.expect_err("jiyu does not take it");
        assert_eq!(err.kind(), std::io::ErrorKind::AddrInUse);

        // Port 0 is free on both loopbacks without releasing anything
        // first, so what comes back is the shape of a reservation alone.
        let held = bind(0).await.expect("both loopbacks have a free port");
        let ips: Vec<_> = held.iter().map(|l| l.local_addr().unwrap().ip()).collect();
        assert_eq!(
            ips,
            [IpAddr::from(Ipv4Addr::LOCALHOST), Ipv6Addr::LOCALHOST.into()],
            "both loopbacks, or the other one is left open"
        );
    }

    #[tokio::test]
    async fn one_loopback_alone_is_not_a_reservation() {
        let six = TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).await.unwrap();
        let port = six.local_addr().unwrap().port();

        // An error, not the v4 half alone: the half this attempt had
        // already bound stays inside `bind` and is dropped there, so no
        // reservation that does not exist holds it.
        let err = bind(port).await.expect_err("one loopback is not enough");
        assert_eq!(err.kind(), std::io::ErrorKind::AddrInUse);
    }

    #[tokio::test]
    async fn a_dev_server_on_every_interface_keeps_its_port() {
        let dev_server = TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0)).await.unwrap();
        let port = dev_server.local_addr().unwrap().port();

        let by = claim(&system(), port)
            .await
            .expect_err("binding loopback beside it would take its loopback traffic");
        assert_eq!(by.map(|by| by.pid), Some(std::process::id()));
    }

    const HOLD_ENV: &str = "JIYU_TEST_HOLD_PORT";

    /// Not a test: the process `take` is asked to stop, started by the
    /// tests below from this same binary.
    #[test]
    #[allow(clippy::print_stdout, reason = "the port goes to the test that started it")]
    fn helper_holding_a_port() {
        use std::io::Write;
        if std::env::var_os(HOLD_ENV).is_none() {
            return;
        }
        let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        println!("{}", listener.local_addr().unwrap().port());
        std::io::stdout().flush().unwrap();
        let started_by = std::os::unix::process::parent_id();
        while std::os::unix::process::parent_id() == started_by {
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    struct Holding {
        child: std::process::Child,
        port: u16,
    }

    impl Holding {
        fn start() -> Self {
            use std::io::BufRead;
            let mut child = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "daemon::reserve::tests::helper_holding_a_port",
                    "--nocapture",
                ])
                .env(HOLD_ENV, "1")
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap();
            let mut lines = std::io::BufReader::new(child.stdout.take().unwrap()).lines();
            let port = lines
                .find_map(|line| line.ok()?.trim().parse().ok())
                .expect("the helper prints its port");
            Self { child, port }
        }
    }

    impl Drop for Holding {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    fn declared(port: u16) -> Reservations {
        Reservations::new(
            vec![ReservedPort {
                port,
                project: "shop".into(),
                standing: Standing::Taken { by: None },
            }],
            no_proxy(),
        )
    }

    #[tokio::test]
    async fn a_holder_is_named_and_stopped_only_once_the_user_agreed() {
        let holding = Holding::start();
        let reservations = declared(holding.port);
        let mut bystander = std::process::Command::new("/bin/sh")
            .args(["-c", "sleep 30"])
            .spawn()
            .unwrap();

        let asked = reservations.take(holding.port, None).await;
        let Taking::InUse { by: Some(by) } = asked else {
            panic!("the holder is named first: {asked:?}");
        };
        assert_eq!(by.pid, holding.child.id());

        let wrong = reservations.take(holding.port, Some(bystander.id())).await;
        assert_eq!(
            wrong,
            Taking::InUse { by: Some(by) },
            "the holder is not the one agreed to"
        );
        assert!(
            bystander.try_wait().unwrap().is_none(),
            "a process the user did not agree to stop is never signalled"
        );
        let _ = bystander.kill();
        let _ = bystander.wait();
    }

    #[tokio::test]
    async fn the_agreed_holder_is_stopped_and_a_port_still_in_use_is_not_taken() {
        const SIGTERM: i32 = 15;
        let mut holding = Holding::start();
        // The other loopback, bound while the helper still has its own, so
        // the port is never one somebody released (docs/design/README.md,
        // テストの決定性).
        let _six = TcpListener::bind((Ipv6Addr::LOCALHOST, holding.port))
            .await
            .unwrap();
        let reservations = declared(holding.port);

        let taking = reservations.take(holding.port, Some(holding.child.id())).await;
        let status = holding.child.wait().unwrap();
        assert_eq!(
            std::os::unix::process::ExitStatusExt::signal(&status),
            Some(SIGTERM),
            "the holder the user agreed to is asked to stop, and not killed"
        );
        let Taking::InUse { by: Some(by) } = taking else {
            panic!("something else still listens, so the port is left to it: {taking:?}");
        };
        assert_eq!(by.pid, std::process::id());
        assert_eq!(
            reservations.rows()[0].standing,
            Standing::Taken { by: Some(by) },
            "`jiyu port` shows who has it now"
        );
    }

    #[tokio::test]
    async fn an_approved_project_config_declares_its_port_and_the_one_approved_first_has_it() {
        // Held by the test, so what is checked is the declaration reaching
        // the rows, and no port is released to be taken again.
        let dev_server = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = dev_server.local_addr().unwrap().port();
        let dir = tempfile::tempdir().unwrap();
        let roots = ["shop", "blog"].map(|name| {
            let root = dir.path().join(name);
            std::fs::create_dir(&root).unwrap();
            std::fs::write(
                root.join("jiyu.toml"),
                format!("[unified_origin]\norigin = \"http://localhost:{port}\"\n"),
            )
            .unwrap();
            root
        });
        let config = crate::config::Config::default();
        let mut approvals = crate::approval::Approvals::default();
        let proxy = no_proxy();
        let read = |approvals: &crate::approval::Approvals| {
            super::super::projects::Configs::read(roots.clone(), approvals, crate::approval::read)
        };
        let reservations = take(&config, &read(&approvals), &approvals, &proxy).await;
        assert!(
            reservations.rows().is_empty(),
            "a config nobody approved declares nothing"
        );

        approvals.approve(crate::approval::read(&roots[0]).unwrap().project, 1);
        reservations
            .add(declarations(&config, &read(&approvals), &approvals).await)
            .await;
        approvals.approve(crate::approval::read(&roots[1]).unwrap().project, 2);
        reservations
            .add(declarations(&config, &read(&approvals), &approvals).await)
            .await;

        let rows = reservations.rows();
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert_eq!((rows[0].port, rows[0].project.as_str()), (port, "shop"));
        assert!(
            matches!(&rows[0].standing, Standing::Taken { by: Some(by) } if by.pid == std::process::id()),
            "{rows:?}"
        );
        assert_eq!(
            rows[1],
            ReservedPort {
                port,
                project: "blog".into(),
                standing: Standing::Lost { to: "shop".into() },
            }
        );
    }

    #[tokio::test]
    async fn only_a_declared_port_is_taken_and_a_held_one_stays_held() {
        let reservations = Reservations::new(
            vec![
                ReservedPort {
                    port: 3000,
                    project: "admin".into(),
                    standing: Standing::Held,
                },
                ReservedPort {
                    port: 3000,
                    project: "shop".into(),
                    standing: Standing::Lost { to: "admin".into() },
                },
            ],
            no_proxy(),
        );
        assert_eq!(reservations.take(3000, None).await, Taking::Held);
        assert_eq!(reservations.take(3001, None).await, Taking::Undeclared);
        assert_eq!(
            held(&reservations.rows()),
            BTreeMap::from([(3000, "admin".to_owned())])
        );
    }

    fn failing() -> List {
        Arc::new(|| Err("no listing".to_owned()))
    }

    #[tokio::test]
    async fn a_port_whose_listeners_could_not_be_listed_is_not_taken() {
        let dev_server = TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0)).await.unwrap();
        let port = dev_server.local_addr().unwrap().port();

        assert_eq!(claim(&failing(), port).await.err(), Some(None));

        let reservations = declared(port).listing(failing());
        assert_eq!(reservations.take(port, None).await, Taking::InUse { by: None });
        assert_eq!(reservations.rows()[0].standing, Standing::Taken { by: None });
    }

    #[tokio::test]
    async fn the_daemon_never_stops_itself_to_take_a_port() {
        let port = 1;
        let own = std::process::id();
        let list: List = Arc::new(move || {
            Ok(vec![ListeningSocket {
                pid: own,
                process_name: "jiyu".into(),
                executable: "/usr/local/bin/jiyu".into(),
                addr: (Ipv4Addr::LOCALHOST, port).into(),
            }])
        });
        let reservations = declared(port).listing(list);
        let taking = reservations.take(port, Some(own)).await;
        assert!(
            matches!(&taking, Taking::InUse { by: Some(by) } if by.pid == own),
            "{taking:?}"
        );
    }

    #[tokio::test]
    async fn a_failed_listing_is_never_a_free_port() {
        assert_eq!(
            standing(&Err("no listing".to_owned()), 1, &[]).await,
            Standing::Taken { by: None }
        );
        assert_eq!(standing(&Ok(Vec::new()), 1, &[]).await, Standing::Free);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn the_listing_runs_off_the_runtime() {
        let runtime = std::thread::current().id();
        let list: List = Arc::new(move || {
            assert_ne!(std::thread::current().id(), runtime);
            Ok(Vec::new())
        });
        assert_eq!(listed(&list).await, Ok(Vec::new()));
    }

    #[tokio::test]
    async fn the_rows_are_looked_up_with_one_listing() {
        let dev_server = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = dev_server.local_addr().unwrap().port();
        let listings = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = Arc::clone(&listings);
        let list: List = Arc::new(move || {
            counted.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Ok(Vec::new())
        });
        let taken = |project: &str| ReservedPort {
            port,
            project: project.into(),
            standing: Standing::Taken { by: None },
        };
        let reservations =
            Reservations::new(vec![taken("shop"), taken("blog"), taken("admin")], no_proxy()).listing(list);

        let rows = reservations.now().await;
        assert_eq!(listings.load(std::sync::atomic::Ordering::Relaxed), 1);
        assert!(
            rows.iter()
                .all(|row| row.standing == Standing::Taken { by: None }),
            "{rows:?}"
        );
    }
}
