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
pub mod listeners;
pub mod logfile;
pub mod notifier;
pub mod records;
pub mod retake;
pub mod rotate;
pub mod starts;
pub mod state;
pub mod upgrade;

pub use api::{Api, ControlServer, Own};

/// Runs the daemon in the foreground until SIGINT, SIGTERM, or a handover
/// to a new binary, and answers with the status to exit with: zero for a
/// stop, and [`jiyu_platform::service::HANDOVER_EXIT`] for a handover, so
/// that launchd starts the successor (ADR 0019).
///
/// Returns zero immediately when this daemon is the third in a minute:
/// launchd restarts only after a failed exit, so returning zero is how a
/// daemon that cannot stay up asks not to be started again ([`starts`]).
/// Nothing is torn down to do it, because at this point nothing has been
/// set up.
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
    let data_dir = jiyu_platform::paths::data_dir()?;
    let store = Store::new(data_dir.join("assignments.json"));
    let mut table = store.load()?;
    // The processes the table records were seen by the daemon before this
    // one. The ones still listening are how their dev servers are recognised
    // rather than named again (#135); the ones that ended while no daemon
    // was watching are nothing to this one, so they go.
    table.forget_ended(|process| jiyu_platform::listen::started_at(process.pid) == Some(process.started_at));
    let choices = crate::choices::Choices::load()?;
    let state::Handles {
        tx,
        routes,
        view,
        records,
        health_history,
        tied_ports,
        choices: chosen,
        events,
        announcements,
        notices,
    } = state::spawn_with(
        // The place a row was assigned to is a question for Git, and the
        // core does no I/O, so it is handed in: a worktree that moved keeps
        // its URLs instead of earning a suffix against the rows it left
        // behind (#190).
        Registry::asking(table, jiyu_detect::git::presence),
        Health::new(crate::choices::load_history()?, choices.declined),
        crate::registered::load(),
    );

    let config = load_config()?;
    let ports = config.get().ports;
    let ssr = crate::ssr::Files::new(&data_dir);

    let ties = tied_ports.clone();
    // The core owns these two, so one task writes each of them.
    tokio::spawn(records::save_ports_on_change(tied_ports.clone()));
    tokio::spawn(records::save_choices_on_change(chosen));
    tokio::spawn(records::save_on_change(store, records.clone()));
    tokio::spawn(records::write_repos_on_change(ssr.clone(), records.clone()));
    tokio::spawn(records::save_history_on_change(health_history));
    tokio::spawn(records::reclaim_deleted(tx.clone(), records));
    // launchd opens the log and appends to it, and nothing there ever
    // shortens it, so the daemon is the only part that can.
    tokio::spawn(rotate::watch(crate::logs::path()?, config.clone()));

    let (notify_urls, urls) = mpsc::unbounded_channel();
    tokio::spawn(announce::run(announcements, notify_urls, config.clone()));
    tokio::spawn(notifier::run(urls, notices, config.clone()));
    start_notifications(&tx).await?;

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
    // That answer is about how this daemon was started, which cannot
    // change; whether jiyu is registered to start at login can, and so can
    // the shell hook, so both are looked at again while it runs.
    tokio::spawn(health::watch_setup(tx.clone()));

    let handover = upgrade::Handover::default();
    // Only the daemon launchd started runs a copy of jiyu inside jiyu.app,
    // and only launchd will start a successor; one started by hand is
    // already running the binary that would be watched, and exiting would
    // leave nothing behind it (ADR 0019).
    if cfg!(target_os = "macos") && started_at_login {
        tokio::spawn(upgrade::watch(
            jiyu_platform::bundle::path(&data_dir),
            env!("CARGO_PKG_VERSION").to_owned(),
            handover.clone(),
        ));
    }

    let proxy = Arc::new(jiyu_proxy::Proxy::new(routes.clone()));
    apply_settings(&proxy, &proxy_settings(&config.get()));
    tokio::spawn(follow_settings(proxy.clone(), config.clone()));
    let standard = serve_http(&tx, &proxy, &ports, started_at_login).await;
    serve_https(&tx, &routes, &proxy, &ports, &data_dir, ssr).await;

    // The names have to resolve before any of the above can be reached,
    // and on most machines the OS does that by itself. Where it does not,
    // `jiyu init` has left a resolver file pointing here, and only then is
    // there anything to answer ([`dns`], ADR 0003).
    let dns_error = dns::start(state::TLD).await;
    // Right after it, because whether the socket was taken is half of the
    // answer and the other half is the machine's. Names that stop
    // resolving cost the user every URL at once, in Safari, curl, and SSR
    // alike, with no dialog to click through — and until #171 this was the
    // one row of the table nothing ever reported.
    tokio::spawn(health::watch_name_resolution(dns_error, tx.clone()));

    // Only a daemon that is missing the standard ports looks for them, and
    // it looks until it can have them, at which point it asks launchd to
    // load jiyu's job again and so stops itself ([`retake`]). A daemon that
    // has them spends nothing on this: no task is started at all.
    if retake::wanted(started_at_login, standard) {
        tokio::spawn(retake::watch(
            jiyu_platform::paths::state_dir()?.join("reload.plist"),
            crate::logs::path()?,
        ));
    }

    // After the ports, because taking them is what answers the question the
    // core asks of every dev server it is told about: whether a URL handed
    // out now would reach anything (ADR 0006). Started before them, the
    // first servers found would be named while that is still unknown.
    tokio::spawn(detector::run(
        tx.clone(),
        config.clone(),
        tied_ports,
        crate::runmark::Marks::located()?,
    ));

    let path = jiyu_platform::paths::control_socket()?;
    let server = ControlServer::bind(&path).await?;
    tracing::info!(socket = %path.display(), "control API listening");
    server
        .serve(
            Api {
                servers: view,
                events,
                ports: ties,
                core: Some(tx),
                rejections: Some(proxy.rejections()),
                refusals: Some(proxy.refusals()),
                own: Own {
                    // launchd sends the daemon's output to its log
                    // (`jiyu_platform::service`); a daemon started by
                    // hand writes to the terminal, and there is nothing
                    // to read back.
                    log: started_at_login.then(crate::logs::path).transpose()?,
                    // Only launchd is ever refused the ports. A daemon the
                    // user started by hand never asked for them, so there
                    // is no holder to name and the reason on file belongs
                    // to another daemon.
                    ports_explanation: started_at_login.then_some(crate::doctor::ports::explanation),
                },
            },
            stop(handover.clone()),
        )
        .await?;
    if !handover.wanted() {
        return Ok(0);
    }
    // The start this exit leads to is one jiyu asked for, so it is not
    // held against the daemon that takes over: launchd cannot tell a
    // handover from a panic, and without this the record of starts could
    // not either ([`starts::note_handover`]). Left to the last moment,
    // because it is spent by the next start whether or not this one
    // reaches it.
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

fn load_config() -> anyhow::Result<Arc<crate::config::Live>> {
    let dir = crate::config::dir()?;
    if let Some(ignored) = crate::config::locate(&dir).ignored {
        tracing::warn!(file = %ignored.display(), "ignored: config.toml is used instead");
    }
    Ok(Arc::new(crate::config::Live::new(dir)))
}

/// Notifications need the daemon to run as jiyu.app (ADR 0019); without it,
/// the degradation table says so.
async fn start_notifications(core: &mpsc::Sender<state::Incoming>) -> anyhow::Result<()> {
    if !cfg!(target_os = "macos") {
        return Ok(());
    }
    if jiyu_platform::notify::available() {
        jiyu_platform::notify::handle_clicks(
            |text| tracing::info!(%text, "copied to the clipboard from a notification"),
        )?;
        tokio::spawn(health::check_notifications(core.clone()));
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
            // Port 80 sends browsers to the HTTPS URL.
            tokio::spawn(jiyu_proxy::serve_redirect(listener));
        } else {
            // The fallback port forwards plain HTTP until the standard ports
            // are available.
            tokio::spawn(jiyu_proxy::serve(listener, proxy.clone()));
        }
    }
    standard
}

/// Without a CA, HTTPS is unavailable but detection, the HTTP proxy, and
/// the control API keep running.
async fn serve_https(
    core: &mpsc::Sender<state::Incoming>,
    routes: &jiyu_proxy::SharedRoutes,
    proxy: &Arc<jiyu_proxy::Proxy>,
    ports: &crate::config::Ports,
    data_dir: &std::path::Path,
    ssr: crate::ssr::Files,
) {
    let ca_dir = data_dir.join("ca");
    let (config, resolver) = match listeners::tls_config(&ca_dir, routes.clone()) {
        Ok(tls) => tls,
        Err(err) => {
            tracing::error!(%err, "HTTPS is unavailable");
            return;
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
        tokio::spawn(jiyu_proxy::serve_tls(listener, proxy.clone(), config.clone()));
    }
    tokio::spawn(health::check_trust(
        jiyu_pki::ca::root_path(&ca_dir),
        core.clone(),
    ));
    tokio::spawn(follow_ca(resolver, ca_dir));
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

/// What the settings file has to say to the proxy: the origins to present,
/// and which of the two request logs are asked for.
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
