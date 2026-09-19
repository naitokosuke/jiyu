//! What happens when a URL is assigned for the first time (ADR 0018):
//! the browser opens it, and the notifier is told about it.

use std::sync::Arc;

use tokio::sync::mpsc;

use super::state;

/// Notifies each newly assigned URL, and opens it in the browser, without
/// taking the focus, if the dev server shows a page (ADR 0018). The page is
/// checked after the URL is assigned, so a slow first page never delays the
/// URL, and the notification does not wait for it.
pub async fn run(
    mut announcements: mpsc::UnboundedReceiver<state::Announcement>,
    notify: mpsc::UnboundedSender<String>,
    config: Arc<crate::config::Live>,
) {
    while let Some(announcement) = announcements.recv().await {
        let _ = notify.send(announcement.url.clone());
        if !config.get().open_in_browser {
            continue;
        }
        tokio::spawn(open_when_it_shows_a_page(announcement));
    }
}

async fn open_when_it_shows_a_page(announcement: state::Announcement) {
    let upstream = announcement.upstream;
    let page = jiyu_detect::page::serves_html(
        upstream.addr,
        upstream.scheme,
        &announcement.host,
        jiyu_detect::page::PAGE_TIMEOUT,
    )
    .await;
    if !page {
        tracing::info!(url = %announcement.url, "not opening: it shows no page");
        return;
    }
    let url = announcement.url.clone();
    match tokio::task::spawn_blocking(move || jiyu_platform::desktop::open_in_background(&url)).await {
        Ok(Ok(())) => tracing::info!(url = %announcement.url, "opened in the browser"),
        Ok(Err(err)) => tracing::warn!(url = %announcement.url, %err, "opening in the browser failed"),
        Err(err) => tracing::warn!(%err, "opening in the browser panicked"),
    }
}
