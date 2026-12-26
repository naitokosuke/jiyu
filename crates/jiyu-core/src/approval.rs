//! Which project configs the user approved, and for which content
//! (ADR 0016, ADR 0031).
//!
//! The core owns the record, so `jiyu setup` and a rewrite by jiyu's own
//! commands are one writer's changes. Reading the file and hashing it is
//! the daemon's and the CLI's (`jiyu::approval`).

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// How many projects the record keeps; past it, the one approved longest
/// ago goes. The same bound as the URLs kept (requirements: 規模).
pub const LIMIT: usize = 500;

pub type Approvals = ApprovalsOf<PathBuf, String>;
pub type Approval = ApprovalOf<PathBuf, String>;
pub type Project = ProjectOf<PathBuf, String>;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ApprovalsOf<P, D> {
    pub approvals: Vec<ApprovalOf<P, D>>,
}

impl<P, D> Default for ApprovalsOf<P, D> {
    fn default() -> Self {
        Self {
            approvals: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalOf<P, D> {
    pub project: ProjectOf<P, D>,
    /// Seconds since the epoch. Says which approval goes first past
    /// [`LIMIT`], and which project was approved first.
    pub at: u64,
}

/// A project's config as it reads now.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectOf<P, D> {
    pub root: P,
    /// The Git directory the worktrees of one repository share; `None`
    /// outside Git.
    pub repository: Option<P>,
    /// SHA-256 of the file's bytes, in lowercase hex.
    pub digest: D,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Standing {
    Approved,
    /// Approved once, here or in another worktree of the repository, with
    /// other content.
    Changed,
    Unapproved,
}

impl<P: PartialEq + Clone, D: PartialEq> ApprovalsOf<P, D> {
    pub fn standing(&self, project: &ProjectOf<P, D>) -> Standing {
        let mut known = false;
        for approval in self
            .approvals
            .iter()
            .filter(|a| same_project(&a.project, project))
        {
            if approval.project.digest == project.digest {
                return Standing::Approved;
            }
            known = true;
        }
        if known {
            Standing::Changed
        } else {
            Standing::Unapproved
        }
    }

    pub fn approves(&self, project: &ProjectOf<P, D>) -> bool {
        self.standing(project) == Standing::Approved
    }

    /// Approves the content in `project` at its root, in place of what was
    /// approved there before.
    pub fn approve(&mut self, project: ProjectOf<P, D>, now: u64) {
        self.approvals.retain(|a| a.project.root != project.root);
        self.approvals.push(ApprovalOf { project, at: now });
        if self.approvals.len() > LIMIT
            && let Some(oldest) = self.approvals[..self.approvals.len() - 1]
                .iter()
                .enumerate()
                .min_by_key(|(_, a)| a.at)
                .map(|(at, _)| at)
        {
            self.approvals.remove(oldest);
        }
    }

    /// `jiyu setup` without `rewritten_from`, and [`Approvals::rewritten`]
    /// with it. Whether the record changed.
    pub fn apply(&mut self, project: ProjectOf<P, D>, rewritten_from: Option<D>, now: u64) -> bool {
        if let Some(before) = rewritten_from {
            return self.rewritten(before, project, now);
        }
        self.approve(project, now);
        true
    }

    /// jiyu's own command replaced the content whose digest was `before`
    /// with `project`. The new content is approved only if the old one
    /// was: what the user chose and saved is the same assent as approving
    /// it, and it says nothing about content they never approved.
    pub fn rewritten(&mut self, before: D, project: ProjectOf<P, D>, now: u64) -> bool {
        let was = ProjectOf {
            root: project.root.clone(),
            repository: project.repository.clone(),
            digest: before,
        };
        if !self.approves(&was) {
            return false;
        }
        self.approve(project, now);
        true
    }
}

fn same_project<P: PartialEq, D>(approved: &ProjectOf<P, D>, project: &ProjectOf<P, D>) -> bool {
    approved.root == project.root
        || (project.repository.is_some() && approved.repository == project.repository)
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn project(root: &str, repository: Option<&str>, digest: &str) -> Project {
        Project {
            root: root.into(),
            repository: repository.map(PathBuf::from),
            digest: digest.to_owned(),
        }
    }

    #[test]
    fn a_project_is_approved_for_the_content_it_was_approved_with() {
        let mut approvals = Approvals::default();
        let shop = project("/src/shop", Some("/src/shop/.git"), "a");
        assert_eq!(approvals.standing(&shop), Standing::Unapproved);

        approvals.approve(shop.clone(), 1);
        assert_eq!(approvals.standing(&shop), Standing::Approved);
        assert_eq!(
            approvals.standing(&project("/src/shop", Some("/src/shop/.git"), "b")),
            Standing::Changed
        );
        assert_eq!(
            approvals.standing(&project("/src/blog", Some("/src/blog/.git"), "a")),
            Standing::Unapproved,
            "the same content in another repository was never shown"
        );
    }

    #[test]
    fn a_worktree_with_the_approved_content_is_approved_and_one_without_it_is_not() {
        let mut approvals = Approvals::default();
        approvals.approve(project("/src/shop", Some("/src/shop/.git"), "a"), 1);

        let fix = project("/src/shop-fix", Some("/src/shop/.git"), "a");
        assert_eq!(approvals.standing(&fix), Standing::Approved);
        let edited = project("/src/shop-edit", Some("/src/shop/.git"), "b");
        assert_eq!(approvals.standing(&edited), Standing::Changed);

        approvals.approve(edited.clone(), 2);
        assert_eq!(approvals.standing(&edited), Standing::Approved);
        assert_eq!(
            approvals.standing(&fix),
            Standing::Approved,
            "approving one worktree leaves the others as they were"
        );
    }

    #[test]
    fn outside_git_only_the_directory_itself_counts() {
        let mut approvals = Approvals::default();
        approvals.approve(project("/tmp/a", None, "x"), 1);
        assert_eq!(
            approvals.standing(&project("/tmp/b", None, "x")),
            Standing::Unapproved
        );
    }

    #[test]
    fn jiyu_s_own_rewrite_keeps_an_approval_and_grants_none() {
        let mut approvals = Approvals::default();
        approvals.approve(project("/src/shop", None, "a"), 1);

        assert!(approvals.rewritten("a".into(), project("/src/shop", None, "b"), 2));
        assert!(approvals.approves(&project("/src/shop", None, "b")));

        // A hand edit to "c", then a rewrite of that: "c" was never approved.
        assert!(!approvals.rewritten("c".into(), project("/src/shop", None, "d"), 3));
        assert_eq!(
            approvals.standing(&project("/src/shop", None, "d")),
            Standing::Changed
        );
        assert!(!approvals.rewritten("a".into(), project("/src/blog", None, "b"), 4));
        assert_eq!(approvals.approvals.len(), 1);
    }

    #[test]
    fn setup_always_changes_the_record_and_a_rewrite_only_from_approved_content() {
        let mut approvals = Approvals::default();
        assert!(!approvals.apply(project("/src/shop", None, "b"), Some("a".into()), 1));
        assert!(approvals.approvals.is_empty());
        assert!(approvals.apply(project("/src/shop", None, "a"), None, 2));
        assert!(approvals.apply(project("/src/shop", None, "b"), Some("a".into()), 3));
        assert!(approvals.approves(&project("/src/shop", None, "b")));
    }

    #[test]
    fn past_the_limit_the_oldest_approval_goes() {
        let mut approvals = Approvals::default();
        for i in 0..=LIMIT {
            let at = u64::try_from(i).unwrap();
            approvals.approve(project(&format!("/src/{i}"), None, "a"), at);
        }
        assert_eq!(approvals.approvals.len(), LIMIT);
        assert!(!approvals.approves(&project("/src/0", None, "a")));
        assert!(approvals.approves(&project("/src/1", None, "a")));
        assert!(approvals.approves(&project(&format!("/src/{LIMIT}"), None, "a")));
    }

    #[test]
    fn past_the_limit_the_approval_just_made_stays_though_the_clock_went_back() {
        let mut approvals = Approvals::default();
        for i in 0..LIMIT {
            approvals.approve(project(&format!("/src/{i}"), None, "a"), 100);
        }
        approvals.approve(project("/src/new", None, "a"), 50);
        assert_eq!(approvals.approvals.len(), LIMIT);
        assert!(approvals.approves(&project("/src/new", None, "a")));
        assert!(!approvals.approves(&project("/src/0", None, "a")));
    }

    #[derive(Clone, Debug)]
    enum Op {
        Approve {
            root: u8,
            repository: Option<u8>,
            digest: u8,
        },
        Rewrite {
            root: u8,
            repository: Option<u8>,
            before: u8,
            after: u8,
        },
    }

    fn op() -> impl Strategy<Value = Op> {
        let place = (0u8..4, proptest::option::of(0u8..2));
        prop_oneof![
            (place.clone(), 0u8..3).prop_map(|((root, repository), digest)| Op::Approve {
                root,
                repository,
                digest
            }),
            (place, 0u8..3, 0u8..3).prop_map(|((root, repository), before, after)| Op::Rewrite {
                root,
                repository,
                before,
                after
            }),
        ]
    }

    fn at(root: u8, repository: Option<u8>, digest: u8) -> Project {
        Project {
            root: format!("/src/{root}").into(),
            repository: repository.map(|r| format!("/git/{r}").into()),
            digest: digest.to_string(),
        }
    }

    /// The model's own reading of ADR 0016: the same root, or a worktree of
    /// the same repository.
    fn mine(made: &Project, asked: &Project) -> bool {
        made.root == asked.root
            || asked
                .repository
                .as_ref()
                .is_some_and(|r| made.repository.as_ref() == Some(r))
    }

    proptest! {
        /// Against a model that keeps every approval ever made and answers
        /// by searching all of them: the record forgets nothing that would
        /// change an answer, below the limit.
        #[test]
        fn the_record_answers_as_every_approval_made_would(ops in proptest::collection::vec(op(), 0..40)) {
            let mut approvals = Approvals::default();
            let mut made: Vec<Project> = Vec::new();
            for (now, op) in (0u64..).zip(ops) {
                match op {
                    Op::Approve { root, repository, digest } => {
                        let project = at(root, repository, digest);
                        approvals.approve(project.clone(), now);
                        made.retain(|p| p.root != project.root);
                        made.push(project);
                    }
                    Op::Rewrite { root, repository, before, after } => {
                        let was = at(root, repository, before);
                        let model_carries = made.iter().any(|p| mine(p, &was) && p.digest == was.digest);
                        let carried = approvals.rewritten(was.digest, at(root, repository, after), now);
                        prop_assert_eq!(carried, model_carries);
                        if carried {
                            let project = at(root, repository, after);
                            made.retain(|p| p.root != project.root);
                            made.push(project);
                        }
                    }
                }
                for root in 0..4 {
                    for repository in [None, Some(0), Some(1)] {
                        for digest in 0..3 {
                            let asked = at(root, repository, digest);
                            let ours: Vec<&Project> = made.iter().filter(|p| mine(p, &asked)).collect();
                            let model = if ours.iter().any(|p| p.digest == asked.digest) {
                                Standing::Approved
                            } else if ours.is_empty() {
                                Standing::Unapproved
                            } else {
                                Standing::Changed
                            };
                            prop_assert_eq!(approvals.standing(&asked), model, "{:?}", asked);
                        }
                    }
                }
                let mut roots: Vec<&PathBuf> = approvals.approvals.iter().map(|a| &a.project.root).collect();
                roots.sort();
                roots.dedup();
                prop_assert_eq!(roots.len(), approvals.approvals.len(), "one approval per root");
            }
        }
    }
}

#[cfg(kani)]
mod verification {
    use super::*;

    const RECORDS: usize = 2;

    type Proved = ApprovalsOf<u8, u8>;
    type Place = ProjectOf<u8, u8>;

    fn any_project() -> Place {
        Place {
            root: kani::any(),
            repository: kani::any(),
            digest: kani::any(),
        }
    }

    fn any_approvals() -> Proved {
        let len: usize = kani::any();
        kani::assume(len <= RECORDS);
        let mut approvals = Vec::with_capacity(RECORDS + 1);
        for _ in 0..len {
            approvals.push(ApprovalOf {
                project: any_project(),
                at: kani::any(),
            });
        }
        Proved { approvals }
    }

    fn one_per_root(approvals: &Proved) -> bool {
        approvals.approvals.iter().enumerate().all(|(i, a)| {
            approvals.approvals[i + 1..]
                .iter()
                .all(|b| b.project.root != a.project.root)
        })
    }

    fn mine(made: &Place, asked: &Place) -> bool {
        made.root == asked.root
            || match asked.repository {
                Some(r) => made.repository == Some(r),
                None => false,
            }
    }

    #[kani::proof]
    #[kani::unwind(4)]
    fn standing_answers_as_the_record_says() {
        let approvals = any_approvals();
        let asked = any_project();

        let standing = approvals.standing(&asked);

        let approved = approvals
            .approvals
            .iter()
            .any(|a| mine(&a.project, &asked) && a.project.digest == asked.digest);
        let known = approvals.approvals.iter().any(|a| mine(&a.project, &asked));
        assert_eq!(standing == Standing::Approved, approved);
        assert_eq!(standing == Standing::Unapproved, !known);
        assert_eq!(approvals.approves(&asked), approved);
        kani::cover!(standing == Standing::Approved);
    }

    type Small = ApprovalsOf<bool, bool>;
    type SmallPlace = ProjectOf<bool, bool>;
    type SmallRecord = ApprovalOf<bool, bool>;

    fn at_root(root: bool) -> SmallPlace {
        SmallPlace {
            root,
            repository: kani::any(),
            digest: kani::any(),
        }
    }

    fn record(project: SmallPlace, at: u64) -> SmallRecord {
        SmallRecord { project, at }
    }

    fn small(records: &[SmallRecord]) -> Small {
        let mut approvals = Vec::with_capacity(records.len() + 1);
        approvals.extend_from_slice(records);
        Small { approvals }
    }

    #[kani::proof]
    #[kani::unwind(3)]
    #[kani::solver(minisat)]
    fn approve_over_one_record_replaces_it_only_at_its_root() {
        let old = record(at_root(false), 0);
        let mut approvals = small(&[old.clone()]);
        let project = at_root(kani::any());

        approvals.approve(project.clone(), 1);

        let new = record(project.clone(), 1);
        if project.root {
            assert!(approvals.approvals == [old, new]);
        } else {
            assert!(approvals.approvals == [new]);
        }
    }

    #[kani::proof]
    #[kani::unwind(4)]
    #[kani::solver(minisat)]
    fn approve_over_two_records_keeps_the_other_root_in_place() {
        let first = record(at_root(false), 0);
        let second = record(at_root(true), 1);
        let mut approvals = small(&[first.clone(), second.clone()]);
        let project = at_root(kani::any());

        approvals.approve(project.clone(), 2);

        let kept = if project.root { first } else { second };
        assert!(approvals.approvals == [kept, record(project, 2)]);
    }

    #[kani::proof]
    #[kani::unwind(5)]
    #[kani::solver(minisat)]
    fn approve_over_three_records_keeps_the_others_in_order() {
        let records: [ApprovalOf<u8, bool>; 3] = [0u8, 1, 2].map(|root| ApprovalOf {
            project: ProjectOf {
                root,
                repository: kani::any(),
                digest: kani::any(),
            },
            at: u64::from(root),
        });
        let mut approvals = ApprovalsOf {
            approvals: Vec::with_capacity(4),
        };
        approvals.approvals.extend_from_slice(&records);
        let root: u8 = kani::any();
        kani::assume(root < 4);
        let project = ProjectOf {
            root,
            repository: kani::any(),
            digest: kani::any(),
        };

        approvals.approve(project.clone(), 3);

        let [a, b, c] = records;
        let new = ApprovalOf { project, at: 3 };
        let expected = match root {
            0 => vec![b, c, new],
            1 => vec![a, c, new],
            2 => vec![a, b, new],
            _ => vec![a, b, c, new],
        };
        assert!(approvals.approvals == expected);
    }

    #[kani::proof]
    #[kani::unwind(4)]
    #[kani::solver(minisat)]
    fn a_rewrite_carries_only_approved_content() {
        let mut approvals = any_approvals();
        kani::assume(one_per_root(&approvals));
        let project = any_project();
        let from: u8 = kani::any();
        let now: u64 = kani::any();
        let mut was = project.clone();
        was.digest = from;
        let approved_before = approvals.approves(&was);
        let before = approvals.clone();

        let rewrite: bool = kani::any();
        let changed = approvals.apply(project.clone(), rewrite.then_some(from), now);

        assert_eq!(changed, !rewrite || approved_before);
        if changed {
            assert!(approvals.approves(&project));
            assert!(
                approvals
                    .approvals
                    .iter()
                    .filter(|a| a.project.root != project.root)
                    .eq(before.approvals.iter().filter(|a| a.project.root != project.root))
            );
        } else {
            assert_eq!(approvals, before);
        }
        kani::cover!(changed && rewrite);
        kani::cover!(!changed);
    }
}
