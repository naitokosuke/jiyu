use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use http_body_util::BodyExt;
use hyper::body::Body as _;
use hyper::body::Incoming;
use hyper::header::{self, HeaderMap, HeaderName, HeaderValue};
use hyper::{Method, Request, Response, StatusCode, Uri, Version};
use jiyu_core::proxy as decide;
use jiyu_core::server::{Scheme, Upstream};

use super::authority::{Authority, NO_HOST, request_authority};
use super::body::{Read, empty, full, read_capped, text};
use super::headers::{
    HOPS_HEADER, append_forwarded_for, header_text, hops, join_cookie_crumbs, path_and_query,
    strip_hop_by_hop, wants_upgrade,
};
use super::listen::Conn;
use super::log::{Answerer, Asked, Carried, Millis, Outcome};
use super::rejections::might_be_rejection;
use super::rewrites::reflect_origin;
use super::upgrade::splice;
use super::{Body, Proxy, observed, outside};
use crate::compat;
use crate::guide::{self, Situation};
use crate::routes::Route;

const MAX_HOPS: u32 = 5;

const INSPECTION_PATIENCE: Duration = Duration::from_secs(2);

enum Target<'a> {
    Dev {
        upstream: Upstream,
        pid: u32,
    },
    Outside {
        uri: Uri,
        client: &'a outside::OutsideClient,
    },
}

struct Template {
    method: Method,
    path: String,
    headers: HeaderMap,
}

impl Template {
    fn new(
        mut parts: hyper::http::request::Parts,
        authority: &Authority,
        upgrade: bool,
        conn: &Conn,
        hops: u32,
    ) -> Self {
        strip_hop_by_hop(&mut parts.headers, upgrade);
        append_forwarded_for(&mut parts.headers, conn.peer);
        join_cookie_crumbs(&mut parts.headers);
        if let Ok(authority) = HeaderValue::try_from(authority.to_string()) {
            parts.headers.insert(header::HOST, authority.clone());
            parts.headers.insert("x-forwarded-host", authority);
        }
        parts
            .headers
            .insert("x-forwarded-proto", HeaderValue::from_static(conn.scheme));
        parts.headers.insert(HOPS_HEADER, HeaderValue::from(hops + 1));
        let path = path_and_query(&parts.uri).to_owned();
        Self {
            method: parts.method,
            path,
            headers: parts.headers,
        }
    }

    fn request(&self, target: &Target<'_>, body: Body) -> Request<Body> {
        let uri = match target {
            Target::Outside { uri, .. } => uri.clone(),
            Target::Dev { upstream, .. } => {
                let scheme = match upstream.scheme {
                    Scheme::Http => "http",
                    Scheme::Https => "https",
                };
                Uri::try_from(format!("{scheme}://{}{}", upstream.addr, self.path))
                    .expect("an address and a path form a URI")
            }
        };
        let mut request = Request::new(body);
        *request.method_mut() = self.method.clone();
        *request.uri_mut() = uri;
        *request.version_mut() = Version::HTTP_11;
        *request.headers_mut() = self.headers.clone();
        request
    }
}

pub(super) async fn handle(
    proxy: Arc<Proxy>,
    req: Request<Incoming>,
    conn: Conn,
) -> Result<Response<Body>, Infallible> {
    let started = Instant::now();
    let asked = Asked::of(&req);
    let authority = match request_authority(&req) {
        Ok(authority) => authority,
        Err(body) => {
            let res = text(StatusCode::BAD_REQUEST, body);
            let host = if body == NO_HOST { "(none)" } else { "(invalid)" };
            tracing::info!(host, ms = %Millis(started.elapsed()), "{asked} -> 400 from jiyu");
            return Ok(res);
        }
    };
    let host = authority.host.clone();
    let mut carried = None;
    let res = forward(&proxy, req, conn, &authority, &mut carried).await;
    let outcome = Outcome {
        carried,
        answered: res.status(),
    };
    if outcome.notable() || proxy.log_requests.load(Ordering::Relaxed) {
        tracing::info!(%host, ms = %Millis(started.elapsed()), "{asked} -> {outcome}");
    }
    Ok(res)
}

async fn forward(
    proxy: &Proxy,
    mut req: Request<Incoming>,
    conn: Conn,
    authority: &Authority,
    carried: &mut Option<Carried>,
) -> Response<Body> {
    let host = authority.host.as_str();
    if let Some(sni) = &conn.sni
        && **sni != *host
    {
        return text(
            StatusCode::MISDIRECTED_REQUEST,
            "This connection is for another name.\n",
        );
    }

    if conn.scheme == "http" && !proxy.answers_for(host) {
        return text(
            StatusCode::MISDIRECTED_REQUEST,
            &format!("This port answers only names under .{}.\n", proxy.tld),
        );
    }

    if let Some(res) = asterisk_form(&req) {
        return res;
    }

    let hops = hops(req.headers());
    if hops >= MAX_HOPS {
        let body = format!(
            "This request has passed through jiyu {hops} times.\n\
             A dev server is probably proxying requests back to jiyu without rewriting the Host header.\n"
        );
        return text(StatusCode::LOOP_DETECTED, &body);
    }

    if req.uri().path().starts_with(guide::RESERVED_PREFIX) {
        return reserved(proxy, &req, host.to_owned());
    }

    let navigation = guide::is_navigation(req.headers());
    let page = proxy.page_of(host, authority, conn.scheme);
    if navigation && let Some(page) = &page {
        proxy.note_navigation(host, page);
    }
    let mut target = match proxy.way(host, req.uri()).await {
        outside::Way::Answer(res) => return res,
        outside::Way::Outside(uri, client) => Target::Outside { uri, client },
        outside::Way::DevServer => {
            let Some((mut upstream, mut pid)) = proxy.current_server(host) else {
                let situation = match proxy.routes.load().get(host) {
                    Some(Route::Stopped) => Situation::Stopped,
                    _ => Situation::Unassigned,
                };
                return proxy.unavailable(host, situation, navigation);
            };
            if proxy.is_suspect(host, upstream.addr) {
                match proxy.wait_for_server(host, upstream.addr).await {
                    Some((server, server_pid)) => {
                        upstream = server;
                        pid = server_pid;
                    }
                    None => return proxy.unavailable(host, Situation::NotAnswering, navigation),
                }
            }
            Target::Dev { upstream, pid }
        }
    };

    let upgrade = wants_upgrade(req.headers());
    let origin = req.headers().get(header::ORIGIN).cloned();
    let browser_origin = (!upgrade).then(|| origin.clone()).flatten();
    let cors = browser_origin
        .as_ref()
        .and_then(|origin| crate::cors::Asked::of(&req, origin, |origin| proxy.serves(origin)));
    let allow_cors = cors
        .as_ref()
        .filter(|asked| proxy.approved.load().allows_cors(host, &asked.api(host)));
    let rewrite = (!upgrade)
        .then(|| {
            let provenance = decide::provenance(
                browser_origin.as_ref().and_then(|v| v.to_str().ok()),
                header_text(req.headers(), header::REFERER),
            )?;
            if !proxy.serves_for(provenance, host) {
                return None;
            }
            if let Some(rewrite) = proxy.rewrites.load().for_host(host) {
                return Some(rewrite.clone());
            }
            let api = jiyu_core::cors::api_of(&decide::origin_host(provenance)?, host, req.uri().path());
            proxy.approved.load().rewrite_for(host, &api).cloned()
        })
        .flatten();
    let client_upgrade = upgrade.then(|| hyper::upgrade::on(&mut req));
    let retryable = req.body().is_end_stream();
    let (mut parts, body) = req.into_parts();
    let converted = proxy.convert_request(host, &mut parts);
    let mut origin_presented = false;
    if converted.is_none()
        && let Some(rewrite) = &rewrite
    {
        let presented = decide::present(
            rewrite,
            header_text(&parts.headers, header::ORIGIN),
            header_text(&parts.headers, header::REFERER),
        );
        if let Some(presented) = presented {
            origin_presented = proxy.present(host, &mut parts.headers, presented);
        }
    }
    let mut template = Template::new(parts, authority, upgrade, &conn, hops);
    if let Target::Outside { uri, .. } = &target {
        outside::address(&mut template.headers, uri);
    } else if let Some(upstream_host) = proxy.upstream_hosts.load().get(host)
        && let Ok(value) = HeaderValue::from_str(upstream_host)
    {
        template.headers.insert(header::HOST, value);
    }

    let mut result = proxy.send(&target, template.request(&target, body.boxed())).await;
    if retryable
        && let Target::Dev { upstream, pid } = &mut target
        && matches!(&result, Err(err) if err.is_connect() && !exhausted(err))
    {
        proxy.mark_suspect(host, upstream.addr);
        if let Some((next, next_pid)) = proxy.wait_for_server(host, upstream.addr).await {
            *upstream = next;
            *pid = next_pid;

            result = proxy.send(&target, template.request(&target, empty())).await;
        }
    }
    let mut res = match (result, &target) {
        (Ok(res), _) => res,
        (Err(err), Target::Outside { uri, .. }) => return outside::not_reached(host, uri, &err),
        (Err(err), Target::Dev { upstream, .. }) => {
            return proxy.not_reached(host, upstream.addr, &err, navigation);
        }
    };
    *carried = Some(Carried {
        from: match &target {
            Target::Dev { upstream, .. } => Answerer::Port(upstream.addr.port()),
            Target::Outside { uri, .. } => Answerer::Upstream(outside::named(uri)),
        },
        status: res.status(),
    });
    if let Some(page) = &page {
        proxy.note_login(host, page, &res);
    }
    let dev_pid = match target {
        Target::Dev { pid, .. } => Some(pid),
        Target::Outside { .. } => None,
    };
    if dev_pid.is_some() {
        proxy.clear_suspect(host);
        if !might_be_rejection(&res) {
            proxy.mark_accepted(host);
        }
    }

    if upgrade && let Some(pid) = dev_pid {
        if res.status() == StatusCode::SWITCHING_PROTOCOLS {
            proxy.mark_upgrade_accepted(host);
        } else if compat::refuses_upgrade(res.status())
            && origin
                .as_ref()
                .and_then(|origin| origin.to_str().ok())
                .is_some_and(|origin| proxy.serves(origin))
        {
            tracing::info!(
                %host,
                status = res.status().as_u16(),
                "the dev server refused a WebSocket handshake for this name"
            );
            proxy.mark_upgrade_refused(host, res.status(), pid);
        }
    }

    if res.status() == StatusCode::SWITCHING_PROTOCOLS
        && let Some(client_upgrade) = client_upgrade
    {
        return splice(client_upgrade, res, proxy.closed(), |err| {
            tracing::debug!(%err, "upgrading the connection failed");
        });
    }

    strip_hop_by_hop(res.headers_mut(), false);
    if dev_pid.is_some()
        && let Some(value) = decide::revalidation(navigation, res.headers().keys().map(HeaderName::as_str))
    {
        res.headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static(value));
    }
    if converted.is_none()
        && let Some(asked) = allow_cors
    {
        if asked.preflight().is_some() && !res.status().is_success() {
            *res.status_mut() = StatusCode::OK;
        }
        let granted = decide::allow(asked.origin(), asked.preflight()).apply(|name, value| {
            if let Ok(value) = HeaderValue::from_str(value) {
                res.headers_mut().insert(name, value);
            }
        });
        proxy.note_allowance(host, &granted);
    }
    if let Some(converted) = &converted {
        converted.answer(res.headers_mut());
    } else if (origin_presented || allow_cors.is_some())
        && let Some(origin) = &browser_origin
    {
        reflect_origin(res.headers_mut(), origin);
    }
    if let Some(asked) = &cors {
        proxy.cors.judge(host, asked, res.status(), res.headers());
    }
    if let Some(pid) = dev_pid
        && might_be_rejection(&res)
    {
        if !navigation {
            let plain = !res.headers().contains_key(header::CONTENT_ENCODING);
            let judge = proxy.judging(host, res.status(), plain, pid);
            return res.map(|body| observed::Observed::new(body, compat::MAX_BODY, judge).boxed());
        }
        let (parts, body) = res.into_parts();
        let bytes = match read_capped(body, compat::MAX_BODY, INSPECTION_PATIENCE).await {
            Ok(Read::Whole(bytes)) => bytes,
            Ok(Read::Streaming { prefix, body }) => {
                return proxy
                    .turned_away(host, parts.status, &prefix, pid)
                    .unwrap_or_else(|| Response::from_parts(parts, body));
            }
            Err(err) => {
                tracing::debug!(%host, %err, "reading the response failed");
                return proxy.unavailable(host, Situation::AnsweredBadly, navigation);
            }
        };
        if let Some(page) = proxy.turned_away(host, parts.status, &bytes, pid) {
            return page;
        }
        proxy.mark_accepted(host);
        return Response::from_parts(parts, full(bytes));
    }
    res.map(BodyExt::boxed)
}

fn exhausted(err: &hyper_util::client::legacy::Error) -> bool {
    std::iter::successors(std::error::Error::source(err), |err| err.source())
        .any(<dyn std::error::Error>::is::<crate::owner::Busy>)
}

fn reserved(proxy: &Proxy, req: &Request<Incoming>, host: String) -> Response<Body> {
    if guide::is_cross_site(req.headers()) {
        return text(
            StatusCode::FORBIDDEN,
            "Requests from other sites are not allowed here.\n",
        );
    }
    if req.uri().path() == guide::EVENTS_PATH && req.method() == Method::GET {
        return guide::events(
            proxy.routes.clone(),
            host,
            guide::Waiting::from_query(req.uri().query()),
        );
    }
    text(StatusCode::NOT_FOUND, "Not found.\n")
}

pub(super) fn asterisk_form<B>(req: &Request<B>) -> Option<Response<Body>> {
    if req
        .uri()
        .path_and_query()
        .is_none_or(|target| target.as_str() != "*")
    {
        return None;
    }
    Some(if req.method() == Method::OPTIONS {
        let mut res = Response::new(empty());
        res.headers_mut()
            .insert(header::CONTENT_LENGTH, HeaderValue::from_static("0"));
        res
    } else {
        text(StatusCode::BAD_REQUEST, "The target * is only for OPTIONS.\n")
    })
}

impl Proxy {
    async fn send(
        &self,
        target: &Target<'_>,
        request: Request<Body>,
    ) -> Result<Response<Incoming>, hyper_util::client::legacy::Error> {
        match target {
            Target::Outside { client, .. } => client.request(request).await,
            Target::Dev { upstream, .. } => match upstream.scheme {
                Scheme::Https => self.https.request(request).await,
                Scheme::Http => self.http.request(request).await,
            },
        }
    }

    fn not_reached(
        &self,
        host: &str,
        addr: SocketAddr,
        err: &hyper_util::client::legacy::Error,
        navigation: bool,
    ) -> Response<Body> {
        tracing::debug!(%host, %err, "forwarding failed");
        if exhausted(err) {
            return text(
                StatusCode::SERVICE_UNAVAILABLE,
                "Every dev server connection jiyu may open is in use, so this request was not sent.\n",
            );
        }
        if err.is_connect() {
            self.mark_suspect(host, addr);
            return self.unavailable(host, Situation::NotAnswering, navigation);
        }
        self.unavailable(host, Situation::AnsweredBadly, navigation)
    }

    fn unavailable(&self, host: &str, situation: Situation, navigation: bool) -> Response<Body> {
        if navigation {
            let routes = self.routes.load();
            return guide::page(host, situation, routes.running_hosts(), self.routes.version());
        }
        match situation {
            Situation::Unassigned => text(
                StatusCode::NOT_FOUND,
                &format!("No dev server has the name {host}.\n"),
            ),
            Situation::Stopped => text(
                StatusCode::SERVICE_UNAVAILABLE,
                &format!("The dev server for {host} is not running.\n"),
            ),
            Situation::NotAnswering => text(
                StatusCode::BAD_GATEWAY,
                &format!("The dev server for {host} is not answering.\n"),
            ),
            Situation::AnsweredBadly => text(
                StatusCode::BAD_GATEWAY,
                &format!("The dev server for {host} sent an answer jiyu could not read.\n"),
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::forward::{Timeouts, hub};
    use crate::limits::DevConnections;

    #[tokio::test(start_paused = true)]
    async fn a_full_pool_of_dev_server_connections_answers_503_and_holds_nothing_against_the_server() {
        let host = "main.shop.localhost";
        let free = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let (routes, addr) = hub(host, free.port());
        let connections = DevConnections::new(1);
        let held = connections.take().await;
        let proxy = Proxy::with_timeouts(
            routes,
            Timeouts {
                connect: Duration::from_millis(200),
                restart_grace: Duration::from_secs(5),
            },
        )
        .sharing(connections);
        let target = Target::Dev {
            upstream: Upstream {
                addr,
                scheme: Scheme::Http,
            },
            pid: 1,
        };
        let request = || Request::get(format!("http://{addr}/")).body(empty()).unwrap();

        let Err(err) = proxy.send(&target, request()).await else {
            panic!("a connection was opened past the limit");
        };
        assert!(exhausted(&err));
        let answer = proxy.not_reached(host, addr, &err, true);
        assert_eq!(answer.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert!(!proxy.is_suspect(host, addr));

        drop(held);
        let Err(err) = proxy.send(&target, request()).await else {
            panic!("nothing listens at {addr}");
        };
        assert!(
            err.is_connect() && !exhausted(&err),
            "a refusal is not a full pool"
        );
        proxy.not_reached(host, addr, &err, true);
        assert!(proxy.is_suspect(host, addr));
    }
}
