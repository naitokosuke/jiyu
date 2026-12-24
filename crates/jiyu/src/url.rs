use std::path::Path;

use jiyu_api::{Place, RunningServer, Servers};
use jiyu_core::server::Placement;

#[derive(Debug, PartialEq, Eq)]
pub enum UrlChoice {
    Urls(Vec<String>),
    StoppedOnly(Vec<String>),
    Ambiguous(Vec<String>),
    Nothing,
}

pub fn url(servers: &Servers, here: &Placement, all: bool) -> UrlChoice {
    let belongs = |place: &Place| match &here.worktree {
        Some(worktree) => place.worktree.as_deref() == Some(path_str(worktree).as_str()),
        None => here.dir.starts_with(&place.dir),
    };
    let running: Vec<&RunningServer> = servers.running.iter().filter(|s| belongs(&s.place)).collect();

    if running.is_empty() {
        let stopped: Vec<&jiyu_api::StoppedName> =
            servers.stopped.iter().filter(|n| belongs(&n.place)).collect();
        if stopped.is_empty() {
            return UrlChoice::Nothing;
        }
        let on_branch: Vec<&jiyu_api::StoppedName> = stopped
            .iter()
            .copied()
            .filter(|n| n.place.branch == here.branch)
            .collect();
        let mine = if on_branch.is_empty() {
            &stopped
        } else {
            &on_branch
        };
        return UrlChoice::StoppedOnly(match nearest(mine, here, |n| &n.place) {
            _ if all => stopped.iter().map(|n| n.url.clone()).collect(),
            Some(name) if on_branch.is_empty() => stopped
                .iter()
                .filter(|n| n.place.dir == name.place.dir)
                .map(|n| n.url.clone())
                .collect(),
            Some(name) => vec![name.url.clone()],
            // Nothing here is this directory's own, so all of them are said,
            // as the running branch says all of an ambiguous worktree's.
            _ => mine.iter().map(|n| n.url.clone()).collect(),
        });
    }
    if all {
        return UrlChoice::Urls(running.iter().map(|s| s.url.clone()).collect());
    }
    match nearest(&running, here, |s| &s.place) {
        Some(server) => UrlChoice::Urls(vec![server.url.clone()]),
        None => UrlChoice::Ambiguous(running.iter().map(|s| s.url.clone()).collect()),
    }
}

fn nearest<'a, T>(items: &[&'a T], here: &Placement, place: impl Fn(&T) -> &Place) -> Option<&'a T> {
    items
        .iter()
        .filter(|item| here.dir.starts_with(&place(item).dir))
        .min_by_key(|item| std::cmp::Reverse(Path::new(&place(item).dir).components().count()))
        .or_else(|| (items.len() == 1).then(|| &items[0]))
        .copied()
}

fn path_str(path: &Path) -> String {
    path.display().to_string()
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use jiyu_api::StoppedName;
    use jiyu_core::name::Origin;

    use super::*;
    use crate::cli::fixtures::{monorepo, place, running};

    fn here(dir: &str) -> Placement {
        Placement {
            worktree: Some(PathBuf::from("/src/shop")),
            branch: Some("main".into()),
            dir: PathBuf::from(dir),
            origin: Origin::Plain { dir: String::new() },
            device: None,
        }
    }

    #[test]
    fn url_prefers_the_server_in_the_working_directory() {
        let urls = url(&monorepo(), &here("/src/shop/apps/api"), false);
        assert_eq!(
            urls,
            UrlChoice::Urls(vec!["https://api.main.shop.localhost".into()])
        );
    }

    #[test]
    fn url_below_a_servers_directory_answers_with_that_server() {
        let urls = url(&monorepo(), &here("/src/shop/apps/api/src/routes"), false);
        assert_eq!(
            urls,
            UrlChoice::Urls(vec!["https://api.main.shop.localhost".into()])
        );
        let servers = Servers {
            running: vec![
                running("https://web.main.shop.localhost", "/src/shop/apps/web"),
                running("https://api.main.shop.localhost", "/src/shop/apps/api"),
            ],
            ..Servers::default()
        };
        assert_eq!(
            url(&servers, &here("/src/shop/apps/web/src"), false),
            UrlChoice::Urls(vec!["https://web.main.shop.localhost".into()])
        );
        assert_eq!(
            url(&servers, &here("/src/shop/apps/webview"), false),
            UrlChoice::Ambiguous(vec![
                "https://web.main.shop.localhost".into(),
                "https://api.main.shop.localhost".into()
            ]),
            "a sibling whose name starts the same is not below it"
        );
    }

    #[test]
    fn url_falls_back_to_the_worktree_root() {
        let urls = url(&monorepo(), &here("/src/shop/docs"), false);
        assert_eq!(urls, UrlChoice::Urls(vec!["https://main.shop.localhost".into()]));
    }

    #[test]
    fn url_all_lists_every_server_in_the_worktree() {
        let UrlChoice::Urls(urls) = url(&monorepo(), &here("/src/shop"), true) else {
            panic!()
        };
        assert_eq!(urls.len(), 2);
    }

    #[test]
    fn url_without_a_root_server_is_ambiguous() {
        let servers = Servers {
            running: vec![
                running("https://web.main.shop.localhost", "/src/shop/apps/web"),
                running("https://api.main.shop.localhost", "/src/shop/apps/api"),
            ],
            ..Servers::default()
        };
        assert!(matches!(
            url(&servers, &here("/src/shop"), false),
            UrlChoice::Ambiguous(_)
        ));
    }

    fn stopped(url: &str, dir: &str) -> StoppedName {
        StoppedName {
            url: url.into(),
            place: place(dir),
            last_used: 1,
        }
    }

    fn monorepo_stopped() -> Servers {
        Servers {
            stopped: vec![
                stopped("https://main.shop.localhost", "/src/shop"),
                stopped("https://api.main.shop.localhost", "/src/shop/apps/api"),
            ],
            ..Servers::default()
        }
    }

    #[test]
    fn url_prefers_the_stopped_name_of_the_working_directory() {
        assert_eq!(
            url(&monorepo_stopped(), &here("/src/shop/apps/api"), false),
            UrlChoice::StoppedOnly(vec!["https://api.main.shop.localhost".into()])
        );
        // The same steps as the running branch: the worktree root for a
        // directory that has no name of its own…
        assert_eq!(
            url(&monorepo_stopped(), &here("/src/shop/docs"), false),
            UrlChoice::StoppedOnly(vec!["https://main.shop.localhost".into()])
        );
        // …and all of them for `--all`.
        let UrlChoice::StoppedOnly(all) = url(&monorepo_stopped(), &here("/src/shop"), true) else {
            panic!("the names of the worktree")
        };
        assert_eq!(all.len(), 2);
    }

    #[test]
    fn url_prefers_the_stopped_name_of_the_branch_checked_out() {
        let mut other = stopped("https://fix.shop.localhost", "/src/shop");
        other.place.branch = Some("fix".into());
        let servers = Servers {
            stopped: vec![other, stopped("https://main.shop.localhost", "/src/shop")],
            ..Servers::default()
        };
        assert_eq!(
            url(&servers, &here("/src/shop"), false),
            UrlChoice::StoppedOnly(vec!["https://main.shop.localhost".into()])
        );
        let UrlChoice::StoppedOnly(all) = url(&servers, &here("/src/shop"), true) else {
            panic!("the names of the worktree")
        };
        assert_eq!(all.len(), 2);
        let mut elsewhere = here("/src/shop");
        elsewhere.branch = Some("other".into());
        let UrlChoice::StoppedOnly(mut names) = url(&servers, &elsewhere, false) else {
            panic!("the names of the directory")
        };
        names.sort();
        assert_eq!(
            names,
            ["https://fix.shop.localhost", "https://main.shop.localhost"]
        );
    }

    #[test]
    fn url_names_every_stopped_url_when_none_is_this_directorys() {
        let servers = Servers {
            stopped: vec![
                stopped("https://web.main.shop.localhost", "/src/shop/apps/web"),
                stopped("https://api.main.shop.localhost", "/src/shop/apps/api"),
            ],
            ..Servers::default()
        };
        let UrlChoice::StoppedOnly(urls) = url(&servers, &here("/src/shop"), false) else {
            panic!("the names of the worktree")
        };
        assert_eq!(urls.len(), 2);
    }

    #[test]
    fn url_reports_stopped_names_when_nothing_runs() {
        let servers = Servers {
            stopped: vec![stopped("https://main.shop.localhost", "/src/shop")],
            ..Servers::default()
        };
        assert_eq!(
            url(&servers, &here("/src/shop"), false),
            UrlChoice::StoppedOnly(vec!["https://main.shop.localhost".into()])
        );
        assert_eq!(
            url(&Servers::default(), &here("/src/shop"), false),
            UrlChoice::Nothing
        );
    }

    #[test]
    fn url_answers_for_this_worktree_and_no_other() {
        let mut elsewhere = running("https://main.blog.localhost", "/src/blog");
        elsewhere.place.worktree = Some("/src/blog".into());
        elsewhere.place.repo = Some("blog".into());
        let servers = Servers {
            running: vec![running("https://main.shop.localhost", "/src/shop"), elsewhere],
            ..Servers::default()
        };

        assert_eq!(
            url(&servers, &here("/src/shop"), false),
            UrlChoice::Urls(vec!["https://main.shop.localhost".into()])
        );

        let mut in_blog = here("/src/blog");
        in_blog.worktree = Some(PathBuf::from("/src/blog"));
        assert_eq!(
            url(&servers, &in_blog, false),
            UrlChoice::Urls(vec!["https://main.blog.localhost".into()])
        );
    }

    #[test]
    fn url_outside_git_answers_for_this_directory() {
        let plain = |url: &str, dir: &str| {
            let mut server = running(url, dir);
            server.place.worktree = None;
            server.place.repo = None;
            server.place.branch = None;
            server
        };
        let servers = Servers {
            running: vec![
                plain("https://site.localhost", "/tmp/site"),
                plain("https://other.localhost", "/tmp/other"),
            ],
            ..Servers::default()
        };
        let here = |dir: &str| Placement {
            worktree: None,
            branch: None,
            dir: PathBuf::from(dir),
            origin: Origin::Plain {
                dir: dir.rsplit('/').next().unwrap_or(dir).to_owned(),
            },
            device: None,
        };

        assert_eq!(
            url(&servers, &here("/tmp/site"), false),
            UrlChoice::Urls(vec!["https://site.localhost".into()])
        );
        assert_eq!(
            url(&servers, &here("/tmp/other"), false),
            UrlChoice::Urls(vec!["https://other.localhost".into()])
        );
        assert_eq!(url(&servers, &here("/tmp/neither"), false), UrlChoice::Nothing);
        assert_eq!(
            url(&servers, &here("/tmp/site/src/pages"), false),
            UrlChoice::Urls(vec!["https://site.localhost".into()]),
            "below a server's directory is still that directory's"
        );
        assert_eq!(
            url(&servers, &here("/tmp/sitemap"), false),
            UrlChoice::Nothing,
            "a sibling whose name starts the same is not below it"
        );
    }
}
