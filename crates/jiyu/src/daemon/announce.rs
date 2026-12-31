use tokio::sync::mpsc;

use super::state;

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
