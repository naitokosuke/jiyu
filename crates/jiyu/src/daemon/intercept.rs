//! The port the browser `jiyu browser` starts sends its HTTPS to, and the
//! domains intercepted there (ADR 0013, ADR 0039).

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use jiyu_api::Servers;
use tokio::net::TcpListener;
use tokio::sync::watch;

use crate::approval::Approvals;

/// The domains are read again after this long, on the next `CONNECT`, so
/// that an approval or an edit counts within seconds without anything
/// being watched in the meantime (requirements: 常駐時の資源).
const FRESH_FOR: Duration = Duration::from_secs(3);

/// The address the browser is pointed at, or `None` when it cannot be
/// listened on, which `jiyu browser` then says.
pub async fn start(
    proxy: Arc<jiyu_proxy::Proxy>,
    servers: watch::Receiver<Arc<Servers>>,
    approvals: watch::Receiver<Arc<Approvals>>,
) -> Option<String> {
    let addr = crate::browser::proxy_addr();
    let listener = match TcpListener::bind(&addr).await {
        Ok(listener) => listener,
        Err(err) => {
            tracing::error!(%addr, %err, "the browser `jiyu browser` starts has nowhere to send its HTTPS, so nothing is intercepted");
            return None;
        }
    };
    let ca_dir = match crate::browser::ca_dir() {
        Ok(dir) => dir,
        Err(err) => {
            tracing::error!(%err, "the browser's CA has no place, so nothing is intercepted");
            return None;
        }
    };
    tracing::info!(%addr, "listening for the browser `jiyu browser` starts");
    let targets = Targets {
        servers,
        approvals,
        held: Mutex::new(None),
    };
    tokio::spawn(jiyu_proxy::serve_intercept(
        listener,
        proxy,
        jiyu_proxy::Intercept {
            is_target: Box::new(move |host| targets.contains(host)),
            ca_dir,
            upstream_roots: Arc::new(jiyu_platform::trust::system_certificates),
        },
    ));
    Some(addr)
}

struct Targets {
    servers: watch::Receiver<Arc<Servers>>,
    approvals: watch::Receiver<Arc<Approvals>>,
    held: Mutex<Option<(Instant, BTreeSet<String>)>>,
}

impl Targets {
    fn contains(&self, host: &str) -> bool {
        let mut held = self
            .held
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let stale = held.as_ref().is_none_or(|(at, _)| at.elapsed() >= FRESH_FOR);
        if stale {
            let servers = Arc::clone(&self.servers.borrow());
            let approvals = Arc::clone(&self.approvals.borrow());
            *held = Some((Instant::now(), targets(roots(&servers), &approvals)));
        }
        held.as_ref().is_some_and(|(_, targets)| targets.contains(host))
    }
}

/// Every project with a URL, stopped ones too: a dev server restarting
/// while its page is open must not let the page's next connection to the
/// API slip past the interception.
fn roots(servers: &Servers) -> BTreeSet<&Path> {
    let running = servers.running.iter().map(|server| &server.place);
    let stopped = servers.stopped.iter().map(|name| &name.place);
    running
        .chain(stopped)
        .map(|place| Path::new(place.worktree.as_deref().unwrap_or(&place.dir)))
        .collect()
}

/// The domains the approved configs among `roots` declare, as they were
/// approved: a config that is unapproved, or changed since, declares none.
pub fn targets<'a>(roots: impl IntoIterator<Item = &'a Path>, approvals: &Approvals) -> BTreeSet<String> {
    roots
        .into_iter()
        .filter_map(|root| crate::approval::approved(approvals, root))
        .flat_map(|file| crate::config::ProjectConfig::of(&file).intercept)
        .map(|domain| domain.trim().trim_end_matches('.').to_ascii_lowercase())
        .filter(|domain| !domain.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(text: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("jiyu.toml"), text).unwrap();
        dir
    }

    fn approve(approvals: &mut Approvals, root: &Path) {
        let file = crate::approval::read(root).unwrap();
        approvals.approve(file.project, 1);
    }

    #[test]
    fn declaring_a_domain_is_what_approving_turns_on() {
        let shop = project("intercept = [\"api.dev.example.com\"]\n");
        let file = crate::approval::read(shop.path()).unwrap();
        assert!(crate::config::ProjectConfig::of(&file).needs_approval());
    }

    #[test]
    fn only_an_approved_config_declares_domains_and_only_as_approved() {
        let shop = project("intercept = [\"API.dev.example.com.\"]\n");
        let blog = project("intercept = [\"auth.example.org\"]\n");
        let mut approvals = Approvals::default();
        let roots = [shop.path(), blog.path()];
        assert!(targets(roots, &approvals).is_empty(), "nothing is approved yet");

        approve(&mut approvals, shop.path());
        assert_eq!(
            targets(roots, &approvals),
            BTreeSet::from(["api.dev.example.com".to_owned()])
        );

        std::fs::write(
            shop.path().join("jiyu.toml"),
            "intercept = [\"api.dev.example.com\", \"evil.example\"]\n",
        )
        .unwrap();
        assert!(
            targets(roots, &approvals).is_empty(),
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
