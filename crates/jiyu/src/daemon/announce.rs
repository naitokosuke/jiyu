//! What happens when a URL is assigned for the first time (ADR 0018):
//! the browser opens it, and the notifier is told about it.

use std::sync::Arc;

use tokio::sync::mpsc;

use super::state;

/// Notifies each newly assigned URL, and opens it in the browser, without
/// taking the focus, if a page is there to look at (ADR 0018). The page is
/// checked after the URL is assigned, so a slow first page never delays the
/// URL, and the notification does not wait for it.
///
/// Only the browser is gated. Every new URL is notified, a screenless
/// server's included, which is what ADR 0018 asks for: the notification and
/// `jiyu ls` are where an API server's URL arrives.
pub async fn run(
    mut announcements: mpsc::UnboundedReceiver<state::Announcement>,
    notify: mpsc::UnboundedSender<String>,
    config: crate::config::Watched,
) {
    while let Some(announcement) = announcements.recv().await {
        let _ = notify.send(announcement.url.clone());
        if !config.borrow().open_in_browser {
            continue;
        }
        tokio::spawn(open_when_it_shows_a_page(announcement));
    }
}

async fn open_when_it_shows_a_page(announcement: state::Announcement) {
    let upstream = announcement.upstream;
    let answer = jiyu_detect::page::shows_a_page(
        upstream.addr,
        upstream.scheme,
        &announcement.host,
        jiyu_detect::page::PAGE_TIMEOUT,
    )
    .await;
    match answer {
        jiyu_detect::page::Answer::Page => {}
        // With the status, because the log is the only place this is said
        // and the status is what tells the two apart: an API answers `200`
        // with JSON, a dev server with no root answers `404` (#189).
        jiyu_detect::page::Answer::NoPage { status } => {
            tracing::info!(url = %announcement.url, status, "not opening: it shows no page");
            return;
        }
        jiyu_detect::page::Answer::Silent => {
            tracing::info!(url = %announcement.url, "not opening: nothing answered `GET /`");
            return;
        }
    }
    let url = announcement.url.clone();
    match tokio::task::spawn_blocking(move || jiyu_platform::desktop::open_in_background(&url)).await {
        Ok(Ok(())) => tracing::info!(url = %announcement.url, "opened in the browser"),
        Ok(Err(err)) => tracing::warn!(url = %announcement.url, %err, "opening in the browser failed"),
        Err(err) => tracing::warn!(%err, "opening in the browser panicked"),
    }
}
