//! Building the name of a dev server from where it runs (ADR 0017).

use serde::{Deserialize, Serialize};

use crate::label;

/// A host name without the TLD, as labels from the most specific to the
/// least specific (`["api", "fix-cart", "shop"]`).
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Name(Vec<String>);

impl Name {
    pub fn labels(&self) -> &[String] {
        &self.0
    }

    pub fn host(&self, tld: &str) -> String {
        let mut host = self.0.join(".");
        host.push('.');
        host.push_str(tld);
        host
    }

    #[must_use]
    pub fn with_suffix(&self, n: u32) -> Name {
        let mut labels = self.0.clone();
        labels[0] = label::with_suffix(&labels[0], n);
        Name(labels)
    }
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
pub(crate) mod verification {
    use super::*;
    use crate::label::MAX_LABEL_LEN;
    use crate::tld::{self, Tld};

    const MAX_NAME_LEN: usize = 253;

    pub(crate) fn is_dns_label(label: &[u8]) -> bool {
        !label.is_empty()
            && label.len() <= MAX_LABEL_LEN
            && label
                .iter()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
            && label[0] != b'-'
            && label[label.len() - 1] != b'-'
    }

    pub(crate) fn is_name_under(host: &str, tld: &str) -> bool {
        let bytes = host.as_bytes();
        if bytes.len() > MAX_NAME_LEN
            || bytes.len() <= tld.len()
            || &bytes[bytes.len() - tld.len()..] != tld.as_bytes()
            || bytes[bytes.len() - tld.len() - 1] != b'.'
        {
            return false;
        }
        let mut start = 0;
        for end in 0..=bytes.len() {
            if end == bytes.len() || bytes[end] == b'.' {
                if !is_dns_label(&bytes[start..end]) {
                    return false;
                }
                start = end + 1;
            }
        }
        true
    }

    pub(crate) fn any_text<const N: usize>() -> String {
        let bytes: [u8; N] = kani::any();
        let len: usize = kani::any();
        kani::assume(len <= N);
        bytes[..len]
            .iter()
            .map(|b| {
                kani::assume(b.is_ascii());
                char::from(*b)
            })
            .collect()
    }

    fn any_suffixed(name: Name) -> Name {
        let n: u32 = kani::any();
        kani::assume(n < SUFFIX);
        if kani::any() { name.with_suffix(n) } else { name }
    }

    const RAW: usize = 2;

    const SUFFIX: u32 = 1000;

    #[kani::proof]
    #[kani::unwind(64)]
    fn plain_host_is_a_name_under_the_tld() {
        let origin = Origin::Plain {
            dir: any_text::<RAW>(),
        };
        let tld = tld::verification::any_tld();

        let host = any_suffixed(origin.base_name()).host(tld.as_str());

        assert!(is_name_under(&host, tld.as_str()));
    }

    #[kani::proof]
    #[kani::unwind(64)]
    fn git_host_is_a_name_under_the_tld() {
        let origin = Origin::Git {
            repo: any_text::<RAW>(),
            branch: kani::any::<bool>().then(any_text::<RAW>),
            worktree_dir: any_text::<RAW>(),
            subdir: kani::any::<bool>().then(any_text::<RAW>),
        };
        let tld = tld::verification::any_tld();

        let host = any_suffixed(origin.base_name()).host(tld.as_str());

        assert!(is_name_under(&host, tld.as_str()));
    }

    #[kani::proof]
    #[kani::unwind(210)]
    fn host_of_the_longest_labels_fits() {
        let long = "a".repeat(MAX_LABEL_LEN + 1);
        let origin = Origin::Git {
            repo: long.clone(),
            branch: Some(long.clone()),
            worktree_dir: String::new(),
            subdir: Some(long),
        };
        let tld = Tld::LOCALHOST;

        let host = any_suffixed(origin.base_name()).host(tld.as_str());

        assert!(is_name_under(&host, tld.as_str()));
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
