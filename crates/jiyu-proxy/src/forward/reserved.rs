use std::sync::Arc;
use std::time::Duration;

use http_body_util::BodyExt;
use hyper::body::Incoming;
use hyper::header::{self, HeaderValue};
use hyper::{Method, Request, Response, StatusCode};
use jiyu_core::proxy as decide;
use tokio::net::TcpListener;

use super::authority::{is_loopback, request_authority};
use super::body::{empty, text};
use super::headers::{header_text, path_and_query};
use super::listen::answer_each;
use super::{Body, Proxy};
use crate::guide;

pub async fn serve_reserved(listener: TcpListener, proxy: Arc<Proxy>, port: u16, project: String) {
    let limits = proxy.limits;
    let closed = proxy.closed();
    answer_each(
        listener,
        limits,
        closed,
        |_| true,
        move |req| {
            let proxy = proxy.clone();
            let project = project.clone();
            async move { answer_reserved(req, &proxy, port, &project).await }
        },
    )
    .await;
}

const FORM_LIMIT: usize = 64 * 1024;
const FORM_DEADLINE: Duration = Duration::from_secs(10);

async fn answer_reserved(req: Request<Incoming>, proxy: &Proxy, port: u16, project: &str) -> Response<Body> {
    if !request_authority(&req).is_ok_and(|authority| is_loopback(&authority.host)) {
        return text(
            StatusCode::MISDIRECTED_REQUEST,
            "This port answers only localhost.\n",
        );
    }
    let method = req.method().clone();
    let path_and_query = path_and_query(req.uri()).to_owned();
    let form = posted_form(req).await;
    match proxy.deliver(port, &path_and_query, form.as_deref()) {
        jiyu_core::login::Delivery::To(url) => login_redirect(port, &url, &method),
        jiyu_core::login::Delivery::Choose(urls) => {
            let fields = form
                .as_deref()
                .filter(|_| method == Method::POST)
                .map(jiyu_core::login::form_fields);
            guide::choose_worktree(port, &urls, fields.as_deref())
        }
        jiyu_core::login::Delivery::Guide => {
            guide::reserved_port(port, project, proxy.routes.load().running_hosts())
        }
    }
}

async fn posted_form(req: Request<Incoming>) -> Option<String> {
    if matches!(*req.method(), Method::GET | Method::HEAD) {
        return None;
    }
    let is_form = header_text(req.headers(), header::CONTENT_TYPE).is_some_and(|value| {
        value.split(';').next().is_some_and(|kind| {
            kind.trim()
                .eq_ignore_ascii_case("application/x-www-form-urlencoded")
        })
    });
    if !is_form {
        return None;
    }
    let body = http_body_util::Limited::new(req.into_body(), FORM_LIMIT);
    let collected = tokio::time::timeout(FORM_DEADLINE, body.collect())
        .await
        .ok()?
        .ok()?;
    String::from_utf8(collected.to_bytes().to_vec()).ok()
}

fn login_redirect(port: u16, url: &str, method: &Method) -> Response<Body> {
    let Ok(location) = HeaderValue::try_from(url) else {
        return text(StatusCode::BAD_REQUEST, "The request cannot be sent on.\n");
    };
    tracing::info!(
        port,
        to = %decide::origin_host(url).unwrap_or_default(),
        "an auth answer to the unified origin went to the worktree that started the login"
    );
    let mut res = Response::new(empty());
    *res.status_mut() = if matches!(*method, Method::GET | Method::HEAD) {
        StatusCode::FOUND
    } else {
        StatusCode::TEMPORARY_REDIRECT
    };
    res.headers_mut().insert(header::LOCATION, location);
    res.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}
