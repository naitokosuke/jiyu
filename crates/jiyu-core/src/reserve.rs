//! The port a project's unified origin is declared on, which the daemon
//! holds for as long as it runs (ADR 0008).
//!
//! The declaration is the project's `rewrite.origin` in the user's own
//! settings, or the `unified_origin.origin` of an approved project config.
//! That value is already the one the API's allow-list names — it is what
//! jiyu presents upstream — so holding its number asks the user for
//! nothing they have not written.
//!
//! Holding it is what makes the rewrite reliable rather than usually in
//! effect: a dev server that took the number first serves the browser
//! directly, and no header of jiyu's is on that path.

use crate::rewrite::Rewrites;

/// The port a unified origin names, when it is one jiyu can hold.
///
/// Only a loopback host with a port of its own: those are the origins a
/// dev server could take from jiyu. An origin naming a deployed API's
/// domain is a rewrite and nothing more, and one with no port is port 80,
/// which jiyu already holds for every name it serves (ADR 0006).
#[must_use]
pub fn port_of(origin: &str) -> Option<u16> {
    let rest = origin
        .strip_prefix("http://")
        .or_else(|| origin.strip_prefix("https://"))?;
    let authority = rest.split('/').next().unwrap_or(rest);
    let (host, port) = authority.rsplit_once(':')?;
    let host = host.trim_start_matches('[').trim_end_matches(']');
    if !is_loopback(&host.to_ascii_lowercase()) {
        return None;
    }
    port.parse().ok().filter(|port| *port != 0)
}

fn is_loopback(host: &str) -> bool {
    host == "localhost" || host == "127.0.0.1" || host == "::1"
}

/// One project's declaration, with a number another project took already
/// settled.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Declaration {
    pub port: u16,
    pub project: String,
    /// The project holding the number instead, when more than one declared
    /// it.
    pub lost_to: Option<String>,
}

/// The user's own declarations, by project name: the order the user can
/// see in their own file, rather than one that turns on which key the
/// parser reached first.
pub fn own(rewrites: &Rewrites) -> impl Iterator<Item = (String, String)> + '_ {
    rewrites
        .iter()
        .filter_map(|(project, rewrite)| Some((project.to_owned(), rewrite.origin.clone()?)))
}

/// Every declaration of `(project, origin)` there is, first come first
/// served.
///
/// Two projects may name one number, and only one of them can have it.
/// The requirements give it to the project approved first, so the caller
/// passes the user's own declarations, which need no approval, and then
/// the approved project configs in the order they were approved. The
/// worktrees of one project declare its number once between them.
#[must_use]
pub fn declared(origins: impl IntoIterator<Item = (String, String)>) -> Vec<Declaration> {
    let mut declarations: Vec<Declaration> = Vec::new();
    for (project, origin) in origins {
        if let Some(port) = port_of(&origin) {
            settle(&mut declarations, project, port);
        }
    }
    declarations
}

fn settle(declarations: &mut Vec<Declaration>, project: String, port: u16) {
    if declarations
        .iter()
        .any(|d| d.port == port && d.project == project)
    {
        return;
    }
    let lost_to = declarations
        .iter()
        .find(|d| d.port == port)
        .map(|first| first.project.clone())
        .filter(|holder| *holder != project);
    declarations.push(Declaration {
        port,
        project,
        lost_to,
    });
}

#[cfg(kani)]
mod verification {
    use super::*;

    const DECLARED: usize = 3;

    fn any_project() -> String {
        String::from(if kani::any() { "a" } else { "b" })
    }

    fn any_port() -> u16 {
        if kani::any() { 3000 } else { 4000 }
    }

    fn holder<'a>(declarations: &'a [Declaration], port: u16) -> Option<&'a String> {
        declarations.iter().find(|d| d.port == port).map(|d| &d.project)
    }

    fn invariant(declarations: &[Declaration]) -> bool {
        declarations.iter().enumerate().all(|(i, d)| {
            let earlier = &declarations[..i];
            !earlier.iter().any(|e| e.port == d.port && e.project == d.project)
                && match holder(earlier, d.port) {
                    None => d.lost_to.is_none(),
                    Some(first) => d.lost_to.as_ref() == Some(first) && *first != d.project,
                }
        })
    }

    fn one_holder_per_port(declarations: &[Declaration]) -> bool {
        declarations.iter().enumerate().all(|(i, d)| {
            d.lost_to.is_some()
                || declarations[..i]
                    .iter()
                    .all(|e| e.port != d.port || e.lost_to.is_some())
        })
    }

    fn any_declarations() -> Vec<Declaration> {
        let mut declarations = Vec::new();
        let len: usize = kani::any();
        kani::assume(len <= DECLARED);
        for _ in 0..len {
            declarations.push(Declaration {
                port: any_port(),
                project: any_project(),
                lost_to: if kani::any() { Some(any_project()) } else { None },
            });
        }
        kani::assume(invariant(&declarations));
        declarations
    }

    #[kani::proof]
    #[kani::unwind(5)]
    #[kani::solver(minisat)]
    fn settle_keeps_the_invariant() {
        let mut declarations = any_declarations();
        let before = declarations.clone();
        let project = any_project();
        let port = any_port();
        let had = before.iter().any(|d| d.port == port && d.project == project);

        settle(&mut declarations, project.clone(), port);

        assert!(invariant(&declarations));
        assert!(one_holder_per_port(&declarations));
        assert!(declarations[..before.len()] == before[..]);
        if had {
            assert!(declarations.len() == before.len());
        } else {
            assert!(declarations.len() == before.len() + 1);
            let added = &declarations[before.len()];
            assert!(added.port == port && added.project == project);
            assert!(
                holder(&declarations, port)
                    .is_some_and(|first| { added.lost_to.is_none() == (*first == project) })
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rewrite::Rewrite;

    fn rewrites(pairs: &[(&str, &str)]) -> Rewrites {
        Rewrites::new(
            pairs
                .iter()
                .map(|(project, origin)| {
                    (
                        (*project).to_owned(),
                        Rewrite {
                            origin: Some((*origin).to_owned()),
                            ..Rewrite::default()
                        },
                    )
                })
                .collect(),
        )
    }

    #[test]
    fn a_loopback_origin_with_a_port_is_a_port_to_hold() {
        assert_eq!(port_of("http://localhost:3000"), Some(3000));
        assert_eq!(port_of("http://127.0.0.1:8080/"), Some(8080));
        assert_eq!(port_of("https://[::1]:443"), Some(443));
        assert_eq!(port_of("http://LOCALHOST:3000"), Some(3000));
    }

    #[test]
    fn nothing_else_is() {
        // The deployed API's own domain: a rewrite, and no port of jiyu's
        // to hold.
        assert_eq!(port_of("https://api.example.com"), None);
        assert_eq!(port_of("https://api.example.com:443"), None);
        // Port 80 on loopback, which jiyu serves every name on already.
        assert_eq!(port_of("http://localhost"), None);
        // Not an origin at all.
        assert_eq!(port_of("localhost:3000"), None);
        assert_eq!(port_of("http://localhost:0"), None);
        assert_eq!(port_of("http://localhost:https"), None);
    }

    #[test]
    fn every_project_that_named_a_port_has_a_declaration() {
        let declared = declared(own(&rewrites(&[
            ("shop", "http://localhost:3000"),
            ("blog", "https://api.example.com"),
            ("docs", "http://127.0.0.1:4000"),
        ])));
        assert_eq!(
            declared,
            vec![
                Declaration {
                    port: 4000,
                    project: "docs".into(),
                    lost_to: None,
                },
                Declaration {
                    port: 3000,
                    project: "shop".into(),
                    lost_to: None,
                },
            ]
        );
    }

    #[test]
    fn one_number_goes_to_one_project_and_the_rest_are_told_which() {
        let declared = declared(own(&rewrites(&[
            ("shop", "http://localhost:3000"),
            ("admin", "http://localhost:3000"),
            ("docs", "http://localhost:3000"),
        ])));
        let standing: Vec<(&str, Option<&str>)> = declared
            .iter()
            .map(|d| (d.project.as_str(), d.lost_to.as_deref()))
            .collect();
        assert_eq!(
            standing,
            vec![("admin", None), ("docs", Some("admin")), ("shop", Some("admin")),],
            "the first by name holds it, and the rest name the holder"
        );
    }

    #[test]
    fn the_project_that_came_first_holds_it_and_its_worktrees_share_it() {
        let origin = "http://localhost:3000".to_owned();
        let declared = declared([
            ("shop".to_owned(), origin.clone()),
            ("admin".to_owned(), origin.clone()),
            ("shop".to_owned(), origin.clone()),
            ("admin".to_owned(), origin),
        ]);
        assert_eq!(
            declared,
            vec![
                Declaration {
                    port: 3000,
                    project: "shop".into(),
                    lost_to: None,
                },
                Declaration {
                    port: 3000,
                    project: "admin".into(),
                    lost_to: Some("shop".into()),
                },
            ],
            "a second worktree of shop is shop again, not a rival"
        );
    }
}
