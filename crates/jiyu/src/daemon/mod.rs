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
//! - [`unified`] tells the proxy which names convert to a unified origin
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
pub mod unified;
pub mod upgrade;

pub use api::{Api, ControlServer, Own};

/// Returns zero immediately when this daemon is the third in a minute:
/// launchd restarts only after a failed exit, so returning zero is how a
/// daemon that cannot stay up asks not to be started again ([`starts`]).
pub async fn run() -> anyhow::Result<u8> {
    api::mark_start();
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
    let dev_connections = dev_connections(jiyu_platform::raise_open_files(jiyu_proxy::OPEN_FILES));
    // Before any file is read. A CLI that finds no socket writes the file
    // itself, and a daemon that had already read it would write its own
    // copy over that at its next save. Bound here, the socket takes the
    // CLI's request and holds it until `serve` answers it (ADR 0044).
    let path = jiyu_platform::paths::control_socket()?;
    let server = ControlServer::bind(&path).await?;
    let data_dir = jiyu_platform::paths::data_dir()?;
    let store = Store::new(data_dir.join("assignments.json"));
    let mut table = store.load()?;
    // The processes the table records were seen by the daemon before this
    // one. The ones still listening are how their dev servers are recognised
    // rather than named again (#135); the ones that ended while no daemon
    // was watching are nothing to this one, so they go.
    table.forget_ended(state::alive);
    let choices = crate::choices::Choices::load()?;
    // Read once: every name, certificate and DNS answer of this daemon
    // ends in it, and another one comes with a restart (ADR 0032).
    let tld = crate::tld::current();
    tracing::info!(%tld, "assigning names under this TLD");
    let state::Handles {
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
    } = state::spawn_with(
        Registry::asking(table, jiyu_detect::git::presence),
        Health::new(crate::choices::load_history()?, choices.declined),
        crate::registered::load(),
        crate::approval::load(),
        tld,
    );

    let config = load_config()?;
    let ports = config.get().ports;
    let ssr = crate::ssr::Files::new(&data_dir);

    let mut tasks = tasks::Tasks::default();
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

    let started_at_login = std::env::var("XPC_SERVICE_NAME").as_deref() == Ok(jiyu_platform::service::LABEL);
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

    apply_settings(&proxy, &proxy_settings(&config.get()));
    tasks.spawn(
        "following the settings",
        follow_settings(proxy.clone(), config.clone()),
    );
    tasks.spawn(
        "following project configs",
        projects::follow(proxy.clone(), view.clone(), approvals.clone()),
    );
    tasks.spawn(
        "following unified origins",
        unified::follow(proxy.clone(), view.clone(), approvals.clone()),
    );
    let standard = serve_http(&tx, &proxy, &ports, started_at_login, &mut tasks).await;
    if serve_https(&routes, &proxy, &ports, &data_dir, ssr, tld, &mut tasks).await {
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

    let dns_error = dns::start(tld.as_str()).await;
    tasks.spawn(
        "checking name resolution",
        health::watch_name_resolution(dns_error, routes.clone(), tx.clone()),
    );

    if retake::wanted(started_at_login, standard) {
        tasks.spawn_may_finish(
            "retaking the standard ports",
            retake::watch(
                jiyu_platform::paths::state_dir()?.join("reload.plist"),
                crate::logs::path()?,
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
            core: tx.clone(),
            ca_dir: crate::browser::ca_dir()?,
            take: Box::new(intercept::bind),
            publish: publish_browser_proxy,
        }),
    );

    let reserved = reserve::take(&config.get(), &approvals.borrow().clone(), &proxy).await;
    tasks.spawn(
        "following reserved ports",
        reserve::follow(reserved.clone(), config.clone(), approvals.clone()),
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
            core: Some(tx),
            rejections: Some(proxy.rejections()),
            refusals: Some(proxy.refusals()),
            own: Own {
                log: started_at_login.then(crate::logs::path).transpose()?,
                ports_explanation: started_at_login.then_some(crate::doctor::ports::explanation),
                reserved,
                network: Some(network),
                browser_proxy: Some(browser_proxy),
                cors: Some(proxy.cors()),
            },
        },
        stop(handover.clone()),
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
            "the daemon's task {:?} {how}, so jiyu exits and launchd starts it again; if this \
             repeats, `jiyu doctor` shows it, and the lines above in this log say what went wrong \
             and belong in a bug report at https://github.com/naitokosuke/jiyu/issues",
            ended.name,
        );
        anyhow::bail!("the daemon's task {:?} {how}", ended.name);
    }
    served?;
    if !handover.wanted() {
        return Ok(0);
    }
    starts::note_handover();
    Ok(jiyu_platform::service::HANDOVER_EXIT)
}

/// Resolves when the daemon should stop serving: on SIGINT or SIGTERM, and
/// on a handover to a new binary, which ends the daemon the same way and
/// differs only in the status it then exits with.
async fn stop(handover: upgrade::Handover) {
    tokio::select! {
        () = api::shutdown_signal() => {}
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
                "the limit on open files could not be raised, so the daemon counts on launchd's \
                 {UNRAISED_OPEN_FILES}"
            );
            UNRAISED_OPEN_FILES
        }
    };
    jiyu_proxy::DevConnections::within(open_files)
}

fn load_config() -> anyhow::Result<Arc<crate::config::Live>> {
    let dir = crate::config::dir()?;
    if let Some(ignored) = crate::config::locate(&dir).ignored {
        tracing::warn!(
            file = %ignored.display(),
            "this file is ignored because config.toml is beside it; move its settings into config.toml and remove it"
        );
    }
    Ok(Arc::new(crate::config::Live::new(dir)))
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

/// Answers whether the ports it took are the standard ones, which is what
/// decides whether jiyu hands out URLs at all and whether it spends
/// anything looking for the ports it is missing ([`retake`]).
async fn serve_http(
    core: &mpsc::Sender<state::Incoming>,
    proxy: &Arc<jiyu_proxy::Proxy>,
    ports: &crate::config::Ports,
    started_at_login: bool,
    tasks: &mut tasks::Tasks,
) -> bool {
    let (http, standard) = listeners::take("http", &listeners::fallback_addrs(ports.http)).await;
    let fallback = format!("{} and {}", ports.http, ports.https);
    health::report(
        core,
        Item::StandardPorts,
        if standard {
            Check::Ok
        } else if started_at_login {
            health::failing(&format!(
                "launchd did not hand over ports 80 and 443, so jiyu can give out no URLs; \
                 it serves on {fallback} meanwhile, and takes the standard ports by itself \
                 once they are free"
            ))
        } else {
            health::failing(&format!(
                "jiyu was not started by launchd, so it has no ports 80 and 443 and can give out \
                 no URLs; it serves on {fallback} meanwhile"
            ))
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
    standard
}

/// Without a CA, HTTPS is unavailable but detection, the HTTP proxy, and
/// the control API keep running. False then, and there is no CA to check
/// the trust of.
async fn serve_https(
    routes: &jiyu_proxy::SharedRoutes,
    proxy: &Arc<jiyu_proxy::Proxy>,
    ports: &crate::config::Ports,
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
    for listener in listeners::take("https", &listeners::fallback_addrs(ports.https))
        .await
        .0
    {
        tasks.spawn(
            "serving HTTPS",
            jiyu_proxy::serve_tls(listener, proxy.clone(), config.clone()),
        );
    }
    tasks.spawn("following the CA", follow_ca(resolver, ca_dir));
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
async fn follow_ca(resolver: Arc<jiyu_pki::Resolver>, dir: std::path::PathBuf) {
    // Longer than the settings watcher's tick, because this reads and parses
    // three files rather than taking one `stat`, and nothing is waiting on
    // it more urgently: the deadline is the first handshake after a renew,
    // and the two sudo prompts that renew asks for take longer than this.
    const EVERY: std::time::Duration = std::time::Duration::from_secs(5);
    loop {
        tokio::time::sleep(EVERY).await;
        match jiyu_pki::Authority::load(&dir) {
            Ok(authority) => {
                if resolver.adopt(authority) {
                    tracing::info!(dir = %dir.display(), "the CA changed; issuing from the new one");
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

/// Keeps the proxy's rewrites, and what it writes about the requests it
/// carries, in step with the settings file.
///
/// The settings are read from disk, so the change is noticed by looking
/// rather than by being told. Looking every few seconds costs one `stat`
/// and keeps the daemon from having to be restarted after an edit — which
/// matters most for the logs: a user turns one on because something is
/// wrong now, and the next request has to be in the log.
async fn follow_settings(proxy: Arc<jiyu_proxy::Proxy>, config: Arc<crate::config::Live>) {
    const EVERY: std::time::Duration = std::time::Duration::from_secs(3);
    let mut current = proxy_settings(&config.get());
    loop {
        tokio::time::sleep(EVERY).await;
        let settings = proxy_settings(&config.get());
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
    use crate::logs::tests::written_while;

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
}
