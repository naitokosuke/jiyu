//! The resident daemon: it owns the state, and every other part reports to
//! it or reads from it (docs/design/README.md).
//!
//! [`run`] starts the parts and then serves the control API until the
//! daemon is asked to stop. Each part lives in its own module:
//!
//! - [`detector`] finds dev servers and says what they are
//! - [`dns`] answers for jiyu's TLD where the resolver does not
//! - [`state`] is the core, the only owner of the state
//! - [`announce`] and [`notifier`] tell the user about new URLs
//! - [`health`] repeats the checks behind the degradation table
//! - [`records`] keeps what the core publishes on disk
//! - [`rotate`] keeps the daemon's own log from growing without bound
//! - [`starts`] notices a daemon that cannot stay up and stops starting it
//! - [`upgrade`] replaces the daemon when the binary behind it changes
//! - [`retake`] takes the standard ports back once they are free again
//! - [`network`] shares the URLs on the local network when asked to
//! - [`projects`] hands the proxy what approved project configs set
//! - [`listeners`] takes the ports, [`api`] serves the control API
//! - [`logfile`] reads the daemon's own log back for the control API

use std::sync::Arc;

use jiyu_core::health::{Check, Health, Item};
use jiyu_core::registry::Registry;
use tokio::sync::mpsc;

use crate::store::Store;

pub mod announce;
pub mod api;
pub mod detector;
pub mod dns;
pub mod health;
pub mod intercept;
pub mod listeners;
pub mod logfile;
pub mod network;
pub mod notifier;
pub mod projects;
pub mod records;
pub mod reserve;
pub mod retake;
pub mod rotate;
pub mod starts;
pub mod state;
pub mod tasks;
pub mod upgrade;

pub use api::{Api, ControlServer, Own};

/// Returns zero immediately when this daemon is the third in a minute:
/// launchd restarts only after a failed exit, so returning zero is how a
/// daemon that cannot stay up asks not to be started again ([`starts`]).
pub async fn run() -> anyhow::Result<u8> {
    let told_to_stop = api::shutdown_signal();
    api::mark_start();
    let path = jiyu_platform::paths::control_socket()?;
    let bound = match ControlServer::bind(&path).await {
        Err(err) if err.is::<api::AlreadyRunning>() => return Err(err),
        bound => bound,
    };
    // Before the store, the config, and every watcher, so that a daemon
    // which panics in one of them has still recorded that it ran.
    if let Some(crashing) = starts::record() {
        tracing::error!(
            starts = crashing.starts,
            within_seconds = crashing.within,
            "jiyu crashed {} times in {}, so it is not starting again; what went wrong is above \
             in this log, `jiyu doctor` says the same, and `jiyu daemon start` tries again",
            crashing.starts,
            starts::seconds(crashing.within),
        );
        return Ok(0);
    }
    let server = bound?;
    let dev_connections = dev_connections(jiyu_platform::raise_open_files(jiyu_proxy::OPEN_FILES));
    let data_dir = jiyu_platform::paths::data_dir()?;
    let store = Store::new(data_dir.join("assignments.json"));
    let mut table = store.load()?;
    // The processes the table records were seen by the daemon before this
    // one. The ones still listening are how their dev servers are recognised
    // rather than named again (#135); the ones that ended while no daemon
    // was watching are nothing to this one, so they go.
    table.forget_ended(state::alive);
    let choices = crate::choices::Choices::load()?;
    let (config, following_config) = crate::config::follow(crate::config::dir()?).await?;
    // Read once: every name, certificate and DNS answer of this daemon
    // ends in it, and another one comes with a restart (ADR 0032).
    let tld = crate::tld::in_effect_now(config.borrow().tld);
    tracing::info!(%tld, "assigning names under this TLD");
    let (
        state::Handles {
            tx,
            routes,
            view,
            records,
            health_history,
            tied_ports,
            approvals,
            choices: chosen,
            events,
            announcements,
            notices,
        },
        keeping_the_state,
    ) = state::actor(
        Registry::asking(table, jiyu_detect::git::presence),
        Health::new(crate::choices::load_history()?, choices.declined),
        crate::registered::load(),
        crate::approval::load(),
        tld,
    );

    let ports = config.borrow().ports.clone();
    let ssr = crate::ssr::Files::new(&data_dir);

    let mut tasks = tasks::Tasks::default();
    tasks.spawn("keeping the state", keeping_the_state);
    tasks.spawn("following the config file", following_config);
    let ties = tied_ports.clone();
    let saved_ports = tied_ports.clone();
    tasks.spawn_saver("saving the tied ports", |stop| {
        records::save_ports_on_change(saved_ports, stop)
    });
    let trust_rechecks = chosen.clone();
    tasks.spawn_saver("saving the choices", |stop| {
        records::save_choices_on_change(chosen, stop)
    });
    let (approvals_path, saved_approvals) = (crate::approval::path()?, approvals.clone());
    tasks.spawn_saver("saving the approvals", |stop| {
        records::save_approvals_on_change(approvals_path, saved_approvals, stop)
    });
    let saved_records = records.clone();
    tasks.spawn_saver("saving the assignments", |stop| {
        records::save_on_change(store, saved_records, stop)
    });
    let (repos, listed) = (ssr.clone(), records.clone());
    tasks.spawn_saver("writing the repository list", |stop| {
        records::write_repos_on_change(repos, listed, stop)
    });
    tasks.spawn_saver("saving the health history", |stop| {
        records::save_history_on_change(health_history, stop)
    });
    tasks.spawn(
        "reclaiming deleted worktrees",
        records::reclaim_deleted(tx.clone(), records),
    );
    // launchd opens the log and appends to it, and nothing there ever
    // shortens it, so the daemon is the only part that can.
    tasks.spawn(
        "rotating the log",
        rotate::watch(crate::logs::path()?, config.clone()),
    );

    let proxy = Arc::new(
        jiyu_proxy::Proxy::new(routes.clone())
            .sharing(dev_connections.clone())
            .under(tld)
            .trusting(Arc::new(jiyu_platform::trust::system_certificates))
            .checking_owners(owner_check()),
    );
    let (notify_urls, urls) = mpsc::unbounded_channel();
    let (tell_refusals, refusals) = mpsc::channel(16);
    proxy.cors().tell(tell_refusals);
    tasks.spawn(
        "announcing URLs",
        announce::run(announcements, notify_urls, config.clone()),
    );
    tasks.spawn(
        "notifying",
        notifier::run(
            urls,
            notices,
            refusals,
            notifier::Told::load(data_dir.join("cors-notified.json")),
            config.clone(),
        ),
    );
    start_notifications(&tx, &mut tasks).await?;

    let started_at_login = jiyu_platform::service::started_by_service();
    health::report(
        &tx,
        Item::Autostart,
        if started_at_login {
            Check::Ok
        } else {
            health::failing("jiyu was started by hand, so it will not start at login")
        },
    )
    .await;
    tasks.spawn("checking the setup", health::watch_setup(tx.clone()));

    let handover = upgrade::Handover::default();
    if cfg!(target_os = "macos") && started_at_login {
        tasks.spawn_may_finish(
            "watching the binary",
            upgrade::watch(
                jiyu_platform::bundle::path(&data_dir),
                env!("CARGO_PKG_VERSION").to_owned(),
                handover.clone(),
            ),
        );
    }

    apply_settings(&proxy, &proxy_settings(&config.borrow()));
    tasks.spawn(
        "following the settings",
        follow_settings(proxy.clone(), config.clone()),
    );
    let (configs, following_configs) = projects::follow(view.clone(), approvals.clone()).await;
    tasks.spawn("reading the project configs", following_configs);
    tasks.spawn(
        "applying the approved project configs",
        projects::apply(proxy.clone(), view.clone(), configs.clone(), approvals.clone()),
    );
    let taken = listeners::take(ports.http, ports.https).await;
    let standard = taken.standard;
    let others_hold_the_ports = taken.others_hold_the_ports();
    let cause = (!standard).then(|| ports_cause(&taken, &ports, started_at_login));
    serve_http(&tx, &proxy, taken.http, cause, &mut tasks).await;
    if serve_https(&routes, &proxy, taken.https, &data_dir, ssr, tld, &mut tasks) {
        tasks.spawn(
            "checking trust",
            health::check_trust(
                jiyu_pki::ca::root_path(&data_dir.join("ca")),
                config.clone(),
                trust_rechecks,
                tx.clone(),
            ),
        );
    }

    let (publish_network, network) = tokio::sync::watch::channel(None);
    tasks.spawn(
        "sharing on the network",
        network::run(network::Parts {
            config: config.clone(),
            routes: routes.clone(),
            tld,
            core: tx.clone(),
            ca_dir: crate::ca::network_dir()?,
            addrs: network::ADDRS.map(str::to_owned),
            advertiser: jiyu_platform::mdns::advertiser(),
            interfaces: jiyu_platform::mdns::interfaces,
            publish: publish_network,
            dev_connections,
        }),
    );

    let dns_error = match dns::start(tld.as_str()).await {
        dns::Started::Serving(socket) => {
            tasks.spawn("answering DNS", dns::serve(socket, tld.as_str()));
            None
        }
        dns::Started::Off => None,
        dns::Started::Failed(err) => Some(err),
    };
    tasks.spawn(
        "checking name resolution",
        health::watch_name_resolution(dns_error, tld, routes.clone(), tx.clone()),
    );

    if retake::wanted(started_at_login, standard, others_hold_the_ports) {
        tasks.spawn_may_finish(
            "retaking the standard ports",
            retake::watch(
                jiyu_platform::paths::state_dir()?.join("reload.plist"),
                crate::logs::path()?,
                handover.clone(),
            ),
        );
    }

    let (publish_browser_proxy, browser_proxy) = tokio::sync::watch::channel(None);
    tasks.spawn(
        "intercepting",
        intercept::run(intercept::Parts {
            proxy: proxy.clone(),
            servers: view.clone(),
            approvals: approvals.clone(),
            configs: configs.clone(),
            core: tx.clone(),
            ca_dir: crate::browser::ca_dir()?,
            take: Box::new(intercept::bind),
            publish: publish_browser_proxy,
        }),
    );

    let settings = Arc::clone(&config.borrow());
    let read = Arc::clone(&configs.borrow());
    let approved = Arc::clone(&approvals.borrow());
    let reserved = reserve::take(&settings, &read, &approved, &proxy).await;
    tasks.spawn(
        "following reserved ports",
        reserve::follow(
            reserved.clone(),
            config.clone(),
            configs.clone(),
            approvals.clone(),
        ),
    );

    tasks.spawn(
        "detecting dev servers",
        detector::run(
            tx.clone(),
            config.clone(),
            tied_ports,
            crate::runmark::Marks::located()?,
            reserved.subscribe(),
        ),
    );

    tracing::info!(socket = %path.display(), "control API listening");
    let serving = server.serve(
        Api {
            servers: view,
            events,
            ports: ties,
            approvals,
            configs,
            core: tx,
            rejections: proxy.rejections(),
            refusals: proxy.refusals(),
            own: Own {
                log: started_at_login.then(crate::logs::path).transpose()?,
                ports_explanation: (started_at_login && cfg!(target_os = "macos"))
                    .then_some(crate::doctor::ports::explanation),
                reserved,
                network: Some(network),
                browser_proxy: Some(browser_proxy),
                cors: Some(proxy.cors()),
            },
        },
        stop(told_to_stop, handover.clone()),
    );
    let (served, failed) = tokio::select! {
        served = serving => (served, None),
        ended = tasks.failed() => (Ok(()), Some(ended)),
    };
    tasks.stop(tasks::SAVE_WITHIN).await;
    if let Some(ended) = failed {
        let how = if ended.panicked { "panicked" } else { "stopped" };
        tracing::error!(
            task = ended.name,
            panicked = ended.panicked,
            "the daemon's task {:?} {how}, so jiyu exits and {} starts it again; if this \
             repeats, `jiyu doctor` shows it, and the lines above in this log say what went wrong \
             and belong in a bug report at https://github.com/naitokosuke/jiyu/issues",
            ended.name,
            jiyu_platform::service::MANAGER,
        );
        anyhow::bail!("the daemon's task {:?} {how}", ended.name);
    }
    served?;
    starts::note_planned_exit();
    if !handover.wanted() {
        return Ok(0);
    }
    Ok(jiyu_platform::service::HANDOVER_EXIT)
}

/// Resolves when the daemon should stop serving: on SIGINT or SIGTERM, and
/// on a handover to a new binary, which ends the daemon the same way and
/// differs only in the status it then exits with.
async fn stop(told_to_stop: impl Future<Output = ()>, handover: upgrade::Handover) {
    tokio::select! {
        () = told_to_stop => {}
        () = handover.asked() => {}
    }
}

const UNRAISED_OPEN_FILES: u64 = 256;

fn dev_connections(raised: std::io::Result<u64>) -> jiyu_proxy::DevConnections {
    let open_files = match raised {
        Ok(open_files) => {
            tracing::info!(
                open_files,
                "the daemon may keep {open_files} files and connections open"
            );
            open_files
        }
        Err(err) => {
            tracing::warn!(
                %err,
                open_files = UNRAISED_OPEN_FILES,
                "the limit on open files could not be raised, so the daemon counts on only \
                 {UNRAISED_OPEN_FILES}"
            );
            UNRAISED_OPEN_FILES
        }
    };
    jiyu_proxy::DevConnections::within(open_files)
}

/// Notifications need the daemon to run as jiyu.app (ADR 0019); without it,
/// the degradation table says so.
async fn start_notifications(
    core: &mpsc::Sender<state::Incoming>,
    tasks: &mut tasks::Tasks,
) -> anyhow::Result<()> {
    if !cfg!(target_os = "macos") {
        return Ok(());
    }
    if jiyu_platform::notify::available() {
        jiyu_platform::notify::handle_clicks(
            |text| tracing::info!(%text, "copied to the clipboard from a notification"),
        )?;
        tasks.spawn(
            "checking notifications",
            health::check_notifications(core.clone()),
        );
    } else {
        health::report(
            core,
            Item::Notifications,
            health::failing("jiyu runs outside jiyu.app, so it cannot show notifications"),
        )
        .await;
    }
    Ok(())
}

fn ports_cause(taken: &listeners::Taken, ports: &crate::config::Ports, by_service: bool) -> String {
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
        crate::doctor::ports::held_by_this_user()
    } else {
        None
    };
    listeners::missing_cause(&listeners::Missing {
        refused,
        fallback: &format!("{} and {}", ports.http, ports.https),
        by_service,
        capable,
        holders,
    })
}

async fn serve_http(
    core: &mpsc::Sender<state::Incoming>,
    proxy: &Arc<jiyu_proxy::Proxy>,
    http: Vec<tokio::net::TcpListener>,
    missing: Option<String>,
    tasks: &mut tasks::Tasks,
) {
    let standard = missing.is_none();
    health::report(
        core,
        Item::StandardPorts,
        match &missing {
            None => Check::Ok,
            Some(cause) => health::failing(cause),
        },
    )
    .await;
    for listener in http {
        if standard {
            tasks.spawn("redirecting HTTP", jiyu_proxy::serve_redirect(listener));
        } else {
            tasks.spawn("serving HTTP", jiyu_proxy::serve(listener, proxy.clone()));
        }
    }
}

/// Without a CA, HTTPS is unavailable but detection, the HTTP proxy, and
/// the control API keep running. False then, and there is no CA to check
/// the trust of.
fn serve_https(
    routes: &jiyu_proxy::SharedRoutes,
    proxy: &Arc<jiyu_proxy::Proxy>,
    https: Vec<tokio::net::TcpListener>,
    data_dir: &std::path::Path,
    ssr: crate::ssr::Files,
    tld: crate::tld::Tld,
    tasks: &mut tasks::Tasks,
) -> bool {
    let ca_dir = data_dir.join("ca");
    let (config, resolver) = match listeners::tls_config(&ca_dir, routes.clone(), tld) {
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
    // Made again at every start, so the bundle follows the OS's CAs and the
    // hooks follow this version of jiyu (ADR 0009).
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

/// Keeps the certificates the daemon presents in step with the CA on disk.
///
/// The CA can be replaced while the daemon runs: `jiyu trust --renew` makes
/// a new one and takes the old root out of the System keychain. The daemon
/// finds that out by looking, as it does with the settings
/// ([`follow_rewrites`]), rather than by being told. Looking covers a CA
/// replaced by any means, not only by that one command, and it leaves the
/// command with no authority over the daemon — nothing has to reach in and
/// restart it, so no connection is dropped that nobody asked to lose.
///
/// The CA is compared by what it contains rather than by when its files
/// were written, since a CA restored from a backup or copied between
/// machines carries whatever timestamps it was given. Only a CA that loads
/// is adopted, so the moment inside `jiyu trust --renew` when the old files
/// are deleted and the new ones are not yet written passes by without
/// anything being swapped in; the next look, a few seconds later, finds the
/// finished CA.
async fn follow_ca(resolver: Arc<jiyu_pki::Resolver>, dir: std::path::PathBuf, tld: crate::tld::Tld) {
    // Longer than the settings watcher's tick, because this reads and parses
    // three files rather than taking one `stat`, and nothing is waiting on
    // it more urgently: the deadline is the first handshake after a renew,
    // and the two sudo prompts that renew asks for take longer than this.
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
            // Expected for a moment while a new CA is being written. A CA
            // that stays unreadable is the trust check's to report, and it
            // is better to keep issuing from the CA already loaded than to
            // stop presenting certificates at all.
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
    dir: &std::path::Path,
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

/// Keeps the proxy's rewrites, and what it writes about the requests it
/// carries, in step with the settings file.
async fn follow_settings(proxy: Arc<jiyu_proxy::Proxy>, mut config: crate::config::Watched) {
    let mut current = proxy_settings(&config.borrow_and_update());
    while config.changed().await.is_ok() {
        let settings = proxy_settings(&config.borrow_and_update());
        if settings != current {
            tracing::debug!("the origins presented to upstreams, or what is logged of them, changed");
            apply_settings(&proxy, &settings);
            current = settings;
        }
    }
}

#[derive(PartialEq)]
struct ProxySettings {
    rewrites: jiyu_core::rewrite::Rewrites,
    log_rewrites: bool,
    log_requests: bool,
}

fn proxy_settings(config: &crate::config::Config) -> ProxySettings {
    ProxySettings {
        rewrites: config.rewrites(),
        log_rewrites: config.logs.rewrites,
        log_requests: config.logs.requests,
    }
}

fn apply_settings(proxy: &jiyu_proxy::Proxy, settings: &ProxySettings) {
    proxy.set_rewrites(settings.rewrites.clone());
    proxy.set_log_rewrites(settings.log_rewrites);
    proxy.set_log_requests(settings.log_requests);
}

pub(crate) fn owner_check() -> jiyu_proxy::owner::OwnerCheck {
    let owners = jiyu_platform::listen::PeerOwners::default();
    Arc::new(move |local, peer| owners.owner(local, peer).is_some())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::logs::tests::written_while;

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

    #[test]
    fn the_start_log_names_the_open_files_the_daemon_runs_with() {
        let written = written_while(|| {
            let _ = super::dev_connections(Ok(10_240));
        });
        assert!(written.contains("open_files=10240"), "{written}");

        let written = written_while(|| {
            let _ = super::dev_connections(Err(std::io::Error::from_raw_os_error(libc::EINVAL)));
        });
        assert!(written.contains("WARN"), "{written}");
        assert!(written.contains("open_files=256"), "{written}");
    }

    #[tokio::test]
    async fn the_owner_check_passes_this_processs_own_listener_and_refuses_an_address_nobody_listens_on() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = tokio::net::TcpStream::connect(listener.local_addr().unwrap())
            .await
            .unwrap();
        let _accepted = listener.accept().await.unwrap();
        let check = owner_check();
        assert!(
            check(client.local_addr().unwrap(), client.peer_addr().unwrap()),
            "a listener of this process, so of this user, is a dev server jiyu may talk to"
        );

        let held = tokio::net::TcpSocket::new_v4().unwrap();
        held.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        assert!(
            !check(client.local_addr().unwrap(), held.local_addr().unwrap()),
            "an address nobody listens on has no owner, so it must not pass"
        );
    }
}
