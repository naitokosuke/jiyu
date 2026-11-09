//! `jiyu cors`: the CORS refusals the proxy suspects, and why (ADR 0037).
#![allow(clippy::print_stdout, reason = "the CLI talks to the user on the terminal")]

use std::fmt::Write;
use std::process::ExitCode;

use jiyu_api::CorsRefusal;

use crate::{client, silence};

pub async fn run() -> anyhow::Result<ExitCode> {
    let socket = jiyu_platform::paths::control_socket()?;
    let refusals = client::cors(&socket).await.map_err(silence::explained)?;
    print!("{}", shown(&refusals));
    Ok(ExitCode::SUCCESS)
}

pub fn shown(refusals: &[CorsRefusal]) -> String {
    if refusals.is_empty() {
        return "jiyu has seen no answer it thinks the browser refused by CORS.\n\
                It sees only requests to jiyu's names: one a page sends straight to another domain does not pass through it.\n"
            .to_owned();
    }
    let mut out = "What follows is an estimate from the requests and answers that passed through jiyu; \
                   the browser's console has the browser's own verdict.\n"
        .to_owned();
    for refusal in refusals {
        let _ = writeln!(out, "\n{}  {}", refusal.project, refusal.api_url());
        let preflight = if refusal.preflight { " (preflight)" } else { "" };
        let _ = writeln!(
            out,
            "    {} {}{preflight} from {}  -> {}",
            refusal.method, refusal.path, refusal.origin, refusal.status
        );
        let _ = writeln!(
            out,
            "    Probably refused: {}",
            refusal.reason.explain(&refusal.origin, refusal.status)
        );
        if refusal.allowed.is_empty() {
            let _ = writeln!(out, "    The answer names no origin the API allows.");
        } else {
            let _ = writeln!(out, "    The API allows: {}", refusal.allowed.join(", "));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use jiyu_api::CorsReason;

    use super::*;

    #[test]
    fn nothing_seen_says_what_jiyu_cannot_see() {
        assert!(shown(&[]).contains("does not pass through it"));
    }

    #[test]
    fn a_refusal_reads_as_the_request_the_guess_and_the_origins_allowed() {
        let refusal = CorsRefusal {
            project: "shop".into(),
            api: "api".into(),
            host: "api.main.shop.localhost".into(),
            path: "/v1/cart".into(),
            method: "OPTIONS".into(),
            origin: "https://main.shop.localhost".into(),
            status: 204,
            preflight: true,
            reason: CorsReason::OtherOrigin,
            allowed: vec!["http://localhost:3000".into()],
        };
        assert_eq!(
            shown(&[refusal]),
            "What follows is an estimate from the requests and answers that passed through jiyu; \
             the browser's console has the browser's own verdict.\n\
             \n\
             shop  https://api.main.shop.localhost\n    \
             OPTIONS /v1/cart (preflight) from https://main.shop.localhost  -> 204\n    \
             Probably refused: the answer allows another origin than https://main.shop.localhost\n    \
             The API allows: http://localhost:3000\n"
        );
    }
}
