use std::sync::atomic::Ordering;

use hyper::header::{self, HeaderMap, HeaderName, HeaderValue};
use jiyu_core::proxy as decide;

use super::Proxy;

const MAX_SHAPES: usize = 256;

impl Proxy {
    pub(crate) fn present(&self, host: &str, headers: &mut HeaderMap, presented: decide::Presented) -> bool {
        let record = presented.apply(|which, value| {
            let name = match which {
                decide::Header::Origin => header::ORIGIN,
                decide::Header::Referer => header::REFERER,
            };
            if let Ok(value) = HeaderValue::from_str(value) {
                headers.insert(name, value);
            }
        });
        self.note_rewrite(host, &record);
        record.origin.presented().is_some()
    }

    fn note_rewrite(&self, host: &str, record: &decide::Record) {
        let origin = Shown(&record.origin);
        let referer = Shown(&record.referer);
        if !self.log_rewrites.load(Ordering::Relaxed) && !self.first_of_its_shape(host, record) {
            return;
        }
        tracing::info!(
            %host,
            origin = %origin,
            referer = %referer,
            "a rewrite changed what this request shows the upstream"
        );
    }

    pub(super) fn note_allowance(&self, host: &str, granted: &decide::Granted) {
        let first = {
            let mut announced = self
                .announced_allowances
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if announced.len() >= MAX_SHAPES {
                announced.clear();
            }
            announced.insert((host.to_owned(), granted.origin.clone(), granted.preflight))
        };
        if !first && !self.log_rewrites.load(Ordering::Relaxed) {
            return;
        }
        tracing::info!(
            %host,
            origin = %granted.origin,
            preflight = granted.preflight,
            "the approved project config had jiyu allow this page by CORS in the answer"
        );
    }

    fn first_of_its_shape(&self, host: &str, record: &decide::Record) -> bool {
        let origin = |url: &str| jiyu_core::forward::origin(url).to_owned();
        let origins = |outcome: &decide::Outcome| match outcome {
            decide::Outcome::NotSent => None,
            decide::Outcome::Kept(sent) => Some((origin(sent), origin(sent))),
            decide::Outcome::Changed { sent, presented } => Some((origin(sent), origin(presented))),
            decide::Outcome::Added { presented } => Some((String::new(), origin(presented))),
        };
        let shape = Shape {
            host: host.to_owned(),
            origin: origins(&record.origin),
            referer: origins(&record.referer),
        };
        let mut announced = self
            .announced
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if announced.len() >= MAX_SHAPES {
            announced.clear();
        }
        announced.insert(shape)
    }
}

#[derive(PartialEq, Eq, Hash)]
pub(super) struct Shape {
    host: String,
    origin: Option<(String, String)>,
    referer: Option<(String, String)>,
}

struct Shown<'a>(&'a decide::Outcome);

impl std::fmt::Display for Shown<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.0 {
            decide::Outcome::NotSent => f.write_str("(not sent)"),
            decide::Outcome::Kept(sent) => write!(f, "{} (kept)", Unqueried(sent)),
            decide::Outcome::Changed { sent, presented } => {
                write!(f, "{} -> {}", Unqueried(sent), Unqueried(presented))
            }
            decide::Outcome::Added { presented } => write!(f, "(not sent) -> {}", Unqueried(presented)),
        }
    }
}

struct Unqueried<'a>(&'a str);

impl std::fmt::Display for Unqueried<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.0.split_once('?') {
            Some((before, _)) => write!(f, "{before}?…"),
            None => f.write_str(self.0),
        }
    }
}

pub(crate) fn reflect_origin(headers: &mut HeaderMap, origin: &HeaderValue) {
    const ALLOW_ORIGIN: HeaderName = header::ACCESS_CONTROL_ALLOW_ORIGIN;
    let Ok(browser) = origin.to_str() else {
        return;
    };
    let vary: Vec<String> = headers
        .get_all(header::VARY)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .map(str::to_owned)
        .collect();
    let allows = headers.contains_key(ALLOW_ORIGIN);
    let Some(reflection) = decide::reflect(browser, allows, vary.iter().map(String::as_str)) else {
        return;
    };
    headers.insert(ALLOW_ORIGIN, origin.clone());
    if reflection.add_vary {
        headers.append(header::VARY, HeaderValue::from_static("Origin"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::forward::hub;

    #[test]
    fn a_changed_header_reads_as_before_and_after_and_an_unchanged_one_says_so() {
        let changed = decide::Outcome::Changed {
            sent: "https://main.shop.localhost".into(),
            presented: "http://localhost:1111".into(),
        };
        assert_eq!(
            Shown(&changed).to_string(),
            "https://main.shop.localhost -> http://localhost:1111"
        );
        let kept = decide::Outcome::Kept("https://main.shop.localhost".into());
        assert_eq!(Shown(&kept).to_string(), "https://main.shop.localhost (kept)");
        assert_eq!(Shown(&decide::Outcome::NotSent).to_string(), "(not sent)");
    }

    #[test]
    fn an_allowance_is_logged_once_unless_every_one_is_asked_for() {
        let (routes, _) = hub("main.shop.localhost", 5173);
        let proxy = Proxy::new(routes);
        let granted = decide::Granted {
            origin: "https://main.shop.localhost".to_owned(),
            preflight: false,
        };
        let logged = |proxy: &Proxy| {
            crate::logged::lines_about("allow this page by CORS", || {
                proxy.note_allowance("api.main.shop.localhost", &granted);
            })
        };

        assert_eq!(logged(&proxy), 1, "the first is logged");
        assert_eq!(logged(&proxy), 0, "the same again is not");
        proxy.set_log_rewrites(true);
        assert_eq!(logged(&proxy), 1, "every one is, when asked for");
    }

    #[test]
    fn the_rewrite_log_leaves_a_referers_query_out() {
        let proxy = Proxy::new(crate::routes::shared(crate::Routes::default()));
        let presented = jiyu_core::unified::present(
            "http://localhost:3000",
            None,
            Some("https://main.shop.localhost/callback?code=SECRET&state=S"),
        )
        .unwrap();
        let leaked = crate::logged::lines_about("SECRET", || {
            let mut headers = HeaderMap::new();
            proxy.present("main.shop.localhost", &mut headers, presented);
        });
        assert_eq!(leaked, 0, "a login's code stays out of daemon.log");
    }
}
