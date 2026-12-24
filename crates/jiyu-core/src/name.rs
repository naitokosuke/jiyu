//! Building the name of a dev server from where it runs (ADR 0017).

use serde::{Deserialize, Serialize};

use crate::label;

/// A host name without the TLD, as labels from the most specific to the
/// least specific (`["api", "fix-cart", "shop"]`).
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
pub struct Name(Vec<String>);

impl<'de> Deserialize<'de> for Name {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let labels = Vec::<String>::deserialize(deserializer)?;
        if labels.is_empty() || !labels.iter().all(|label| is_label(label)) {
            return Err(serde::de::Error::custom(
                "a name is one or more DNS labels of lowercase letters, digits and hyphens",
            ));
        }
        Ok(Name(labels))
    }
}

fn is_label(label: &str) -> bool {
    (1..=label::MAX_LABEL_LEN).contains(&label.len())
        && label
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !label.starts_with('-')
        && !label.ends_with('-')
}

impl Name {
    pub fn labels(&self) -> &[String] {
        &self.0
    }

    pub fn host(&self, tld: &str) -> String {
        let mut host = String::new();
        self.push_host(&mut host, tld);
        host
    }

    pub fn push_host(&self, into: &mut String, tld: &str) {
        let labels: usize = self.0.iter().map(|label| label.len() + 1).sum();
        into.reserve(labels.max(1) + tld.len());
        if self.0.is_empty() {
            into.push('.');
        }
        for label in &self.0 {
            into.push_str(label);
            into.push('.');
        }
        into.push_str(tld);
    }

    #[must_use]
    pub fn with_suffix(&self, n: u32) -> Name {
        let mut labels = self.0.clone();
        labels[0] = label::with_suffix(&labels[0], n);
        Name(labels)
    }
}

pub const MAX_LABELS: usize = 4;

pub fn is_within(host: &str, tld: &str) -> bool {
    let Some(rest) = host.strip_suffix(tld).and_then(|rest| rest.strip_suffix('.')) else {
        return false;
    };
    label::count_labels(rest).is_some_and(|count| count <= MAX_LABELS)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Origin {
    Git {
        /// Repository name, from the `origin` remote or the main worktree's directory.
        repo: String,
        /// Checked-out branch; `None` for a detached HEAD.
        branch: Option<String>,
        /// Directory name of the worktree, used when there is no branch.
        worktree_dir: String,
        /// Name of the working directory when it is not the worktree root.
        subdir: Option<String>,
    },
    Plain {
        /// Name of the working directory.
        dir: String,
    },
}

impl Origin {
    pub fn base_name(&self) -> Name {
        match self {
            Origin::Git {
                repo,
                branch,
                worktree_dir,
                subdir,
            } => {
                let branch = label::normalize(branch.as_deref().unwrap_or(worktree_dir));
                let repo = label::normalize(repo);
                let labels = match subdir {
                    Some(dir) => vec![label::normalize(dir), branch, repo],
                    None => vec![branch, repo],
                };
                Name(labels)
            }
            Origin::Plain { dir } => Name(vec![label::normalize(dir)]),
        }
    }
}

/// Repository name at the end of a remote URL, without `.git`.
///
/// Handles `https://host/owner/repo.git`, `git@host:owner/repo.git`,
/// `ssh://git@host/owner/repo`, and local paths, with or without a trailing
/// slash.
pub fn repo_name_from_remote(url: &str) -> Option<String> {
    let trimmed = url.trim().trim_end_matches('/');
    let last = trimmed.rsplit(['/', ':']).next()?;
    let name = last.strip_suffix(".git").unwrap_or(last);
    (!name.is_empty()).then(|| name.to_owned())
}

#[cfg(kani)]
mod verification {
    use super::*;

    const HOST: usize = 14;

    const TLD: &str = "test";

    #[kani::proof]
    #[kani::unwind(16)]
    fn a_host_is_within_the_tld_exactly_when_up_to_four_labels_come_before_it() {
        let bytes: [u8; HOST] = kani::any();
        let len: usize = kani::any();
        kani::assume(len <= HOST);
        let Ok(host) = std::str::from_utf8(&bytes[..len]) else {
            return;
        };

        let shaped = len > TLD.len() && {
            let dot = len - TLD.len() - 1;
            bytes[dot] == b'.'
                && &bytes[dot + 1..len] == TLD.as_bytes()
                && label::count_labels(&host[..dot]).is_some_and(|count| (1..=MAX_LABELS).contains(&count))
        };

        assert!(is_within(host, TLD) == shaped);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(branch: Option<&str>, subdir: Option<&str>) -> Origin {
        Origin::Git {
            repo: "shop".into(),
            branch: branch.map(Into::into),
            worktree_dir: "shop-fix-cart".into(),
            subdir: subdir.map(Into::into),
        }
    }

    #[test]
    fn root_process_gets_branch_and_repo() {
        let name = git(Some("fix/cart"), None).base_name();
        assert_eq!(name.host("localhost"), "fix-cart.shop.localhost");
    }

    #[test]
    fn default_branch_is_not_omitted() {
        let name = git(Some("main"), None).base_name();
        assert_eq!(name.host("localhost"), "main.shop.localhost");
    }

    #[test]
    fn subdirectory_process_gets_its_directory_first() {
        let name = git(Some("new-checkout"), Some("api")).base_name();
        assert_eq!(name.host("localhost"), "api.new-checkout.shop.localhost");
    }

    #[test]
    fn detached_head_uses_the_worktree_directory() {
        let name = git(None, None).base_name();
        assert_eq!(name.host("localhost"), "shop-fix-cart.shop.localhost");
    }

    #[test]
    fn plain_directory_gets_one_label() {
        let name = Origin::Plain {
            dir: "My Site".into(),
        }
        .base_name();
        assert_eq!(name.host("localhost"), "my-site.localhost");
    }

    #[test]
    fn suffix_goes_on_the_first_label() {
        let name = git(Some("main"), Some("api")).base_name().with_suffix(2);
        assert_eq!(name.host("localhost"), "api-2.main.shop.localhost");
    }

    #[test]
    fn a_host_is_the_labels_joined_and_the_tld_after_them() {
        for labels in [vec![], vec!["shop"], vec!["api", "fix-cart", "shop"]] {
            let name = Name(labels.iter().map(|label| (*label).to_owned()).collect());
            let joined = format!("{}.localhost", labels.join("."));
            let host = name.host("localhost");
            assert_eq!(host, joined);
            assert_eq!(host.capacity(), host.len(), "{joined}");
            let mut after = "https://".to_owned();
            name.push_host(&mut after, "localhost");
            assert_eq!(after, format!("https://{joined}"));
        }
    }

    #[test]
    fn a_host_is_within_the_tld_when_up_to_four_labels_come_before_it() {
        for host in [
            "a.localhost",
            "main.shop.localhost",
            "api-2.main.shop.localhost",
            "a.b.c.d.localhost",
        ] {
            assert!(is_within(host, "localhost"), "{host}");
        }
        for host in [
            "a.b.c.d.e.localhost",
            "localhost",
            ".localhost",
            "alocalhost",
            "a.test",
            "a.localhost.",
            "a..localhost",
            "Main.shop.localhost",
            "-a.localhost",
            "a_b.localhost",
            "",
        ] {
            assert!(!is_within(host, "localhost"), "{host}");
        }
        assert!(is_within("main.shop.test", "test"));
    }

    #[test]
    fn repo_names_from_remote_urls() {
        for url in [
            "https://github.com/acme/shop.git",
            "https://github.com/acme/shop",
            "https://github.com/acme/shop/",
            "git@github.com:acme/shop.git",
            "ssh://git@github.com/acme/shop",
            "/srv/git/shop.git",
            "git@host:shop.git",
        ] {
            assert_eq!(repo_name_from_remote(url).as_deref(), Some("shop"), "{url}");
        }
        assert_eq!(repo_name_from_remote(""), None);
        assert_eq!(repo_name_from_remote("https://github.com/acme/.git"), None);
    }
}
