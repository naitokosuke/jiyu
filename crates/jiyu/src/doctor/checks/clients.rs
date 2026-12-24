use jiyu_core::health::Item;

use crate::doctor::{Finding, clients};
use crate::ssr;
use crate::tld::Tld;

pub(super) async fn clients_finding(
    tld: Tld,
    home: &std::path::Path,
    ca_root: &std::path::Path,
    daemon_running: bool,
    trusted: bool,
    declined: &std::collections::BTreeSet<Item>,
) -> Finding {
    let url = format!("https://jiyu-doctor.{tld}");
    if !daemon_running {
        return clients::not_running(&url);
    }
    let in_repo = match (ssr::Files::locate(), std::env::current_dir()) {
        (Ok(files), Ok(dir)) => clients::inside_a_repo_with_a_url(&files.repos, &dir),
        _ => false,
    };
    let proxy = ssr::proxy::in_the_way(tld.as_str());
    let bypass = ssr::proxy::bypass_here(tld.as_str());
    let asked = clients::ask_all(&url, bypass.as_deref()).await;
    let chose_this = declined.contains(&Item::Trust) || declined.contains(&Item::ShellHook);
    clients::finding(
        &url,
        &asked,
        chose_this,
        &clients::Surroundings {
            trusted,
            in_repo,
            variables_set: clients::variables_set_here(),
            browsers: clients::browsers_installed(home),
            ca_root: ca_root.to_owned(),
            store: clients::Store::here(home),
            proxy,
            tld: tld.as_str(),
        },
    )
}
