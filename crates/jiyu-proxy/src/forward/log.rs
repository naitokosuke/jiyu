use std::time::Duration;

use hyper::{Method, Request, StatusCode};

pub(super) struct Asked {
    method: Method,
    path: String,
    query: bool,
}

impl Asked {
    pub(super) fn of<B>(req: &Request<B>) -> Self {
        Self {
            method: req.method().clone(),
            path: req.uri().path().to_owned(),
            query: req.uri().query().is_some(),
        }
    }
}

impl std::fmt::Display for Asked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {}", self.method, self.path)?;
        if self.query {
            f.write_str("?…")?;
        }
        Ok(())
    }
}

pub(super) struct Carried {
    pub(super) from: Answerer,
    pub(super) status: StatusCode,
}

pub(super) enum Answerer {
    Port(u16),
    Upstream(String),
}

pub(super) struct Outcome {
    pub(super) carried: Option<Carried>,
    pub(super) answered: StatusCode,
}

impl Outcome {
    pub(super) fn notable(&self) -> bool {
        match &self.carried {
            Some(carried) => carried.status.is_client_error() || carried.status.is_server_error(),
            None => true,
        }
    }
}

impl std::fmt::Display for Outcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.carried {
            Some(Carried {
                from: Answerer::Port(port),
                status,
            }) => write!(f, "{} from port {port}", status.as_u16()),
            Some(Carried {
                from: Answerer::Upstream(upstream),
                status,
            }) => write!(f, "{} from {upstream}", status.as_u16()),
            None => write!(f, "{} from jiyu", self.answered.as_u16()),
        }
    }
}

pub(crate) struct Millis(pub(crate) Duration);

impl std::fmt::Display for Millis {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:.1}", self.0.as_secs_f64() * 1000.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_log_names_what_answered() {
        let outcome = |from| Outcome {
            carried: Some(Carried {
                from,
                status: StatusCode::NOT_FOUND,
            }),
            answered: StatusCode::NOT_FOUND,
        };
        assert_eq!(outcome(Answerer::Port(5173)).to_string(), "404 from port 5173");
        assert_eq!(
            outcome(Answerer::Upstream("https://dev-api.example.com".into())).to_string(),
            "404 from https://dev-api.example.com"
        );
    }

    #[test]
    fn the_log_times_a_request_in_milliseconds_to_a_tenth() {
        assert_eq!(Millis(Duration::from_micros(1_500)).to_string(), "1.5");
        assert_eq!(Millis(Duration::from_millis(250)).to_string(), "250.0");
    }
}
