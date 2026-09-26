//! The answer check as a state machine (docs/design/README.md,
//! 開発サーバーの判定).
//!
//! Detection connects to a listening port and reads what comes back
//! (`jiyu_detect::probe`); what to make of it is decided here, with no
//! socket in sight. An answer is one of three things: HTTP, another
//! protocol, or nothing yet. The first two are verdicts. The third is not,
//! however often it comes back: a dev server that opens its port before it
//! can answer looks exactly like one that never will (#144), so the check
//! is repeated, at a growing interval, until the port says something or
//! goes away.
//!
//! Only "another protocol" ends the check with no URL. A port that answers
//! with bytes that are not an HTTP status line, or that speaks before it
//! is spoken to, belongs to a protocol, and a process does not start
//! speaking HTTP on a port it already answers on.

use std::time::Duration;

use crate::server::Scheme;

/// What one connection to the port learned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    /// An HTTP status line came back, over plain TCP or TLS.
    Http(Scheme),
    /// Bytes that are not an HTTP status line, or a greeting sent before
    /// anything was asked.
    NotHttp(NotHttp),
    /// Nothing that says what the port speaks: the connection was held
    /// open without an answer, closed without one, or refused.
    Unknown,
}

/// The two ways a port shows it speaks something other than HTTP.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotHttp {
    /// It wrote before it read, as SSH, SMTP and `MySQL` do. No HTTP server
    /// does that.
    SpeaksFirst,
    /// It read the request and answered with something else.
    Answered,
}

impl NotHttp {
    /// The reason `jiyu ls --all` shows.
    pub fn reason(self) -> &'static str {
        match self {
            NotHttp::SpeaksFirst => "speaks first, so it is not HTTP",
            NotHttp::Answered => "answered, but not with HTTP",
        }
    }
}

/// What the check concluded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Web(Scheme),
    NotHttp(NotHttp),
}

/// A check that has not concluded: how many connections have come back
/// with nothing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pending {
    unanswered: u32,
}

/// What to do after an answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Next {
    Decided(Verdict),
    /// Ask again after `after`. `notice` is set once, when the port has
    /// gone unanswered for as long as a starting dev server takes, so
    /// that `jiyu ls --all` can say the check is still open rather than
    /// showing nothing at all; a later verdict replaces it.
    Again {
        after: Duration,
        pending: Pending,
        notice: Option<&'static str>,
    },
}

/// How long a port is asked every second before the interval starts to
/// grow. A dev server that holds its port while it builds needs about
/// this: Nuxt's Nitro logged `built in 9337ms` on the run in #144, and
/// answered nothing until then. A minute covers a cold build with room,
/// and one connection a second costs nothing worth saving.
pub const FAST_CHECKS: u32 = 60;

/// The interval while the check is young.
pub const FAST_INTERVAL: Duration = Duration::from_secs(1);

/// The interval the growth stops at. Half a minute keeps a port that
/// finally answers from waiting long for its URL, and is cheap enough to
/// keep asking for the life of the process.
pub const MAX_INTERVAL: Duration = Duration::from_secs(30);

/// What `jiyu ls --all` says about a port whose check is still open.
pub const STILL_CHECKING: &str = "has not answered HTTP yet; still checking";

impl Pending {
    /// A check that has not asked yet.
    pub const fn new() -> Self {
        Self { unanswered: 0 }
    }

    /// How many connections have come back with nothing.
    pub const fn unanswered(self) -> u32 {
        self.unanswered
    }

    /// The interval before the next connection, given how many have come
    /// back with nothing: every second for the first minute, then doubling
    /// up to [`MAX_INTERVAL`].
    pub fn interval(self) -> Duration {
        if self.unanswered <= FAST_CHECKS {
            return FAST_INTERVAL;
        }
        let doublings = (self.unanswered - FAST_CHECKS).min(16);
        (FAST_INTERVAL * 2u32.pow(doublings)).min(MAX_INTERVAL)
    }
}

/// Takes an answer and says what to do next.
pub fn step(pending: Pending, answer: Answer) -> Next {
    match answer {
        Answer::Http(scheme) => Next::Decided(Verdict::Web(scheme)),
        Answer::NotHttp(why) => Next::Decided(Verdict::NotHttp(why)),
        Answer::Unknown => {
            let pending = Pending {
                unanswered: pending.unanswered.saturating_add(1),
            };
            Next::Again {
                after: pending.interval(),
                pending,
                notice: (pending.unanswered == FAST_CHECKS).then_some(STILL_CHECKING),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_minute_is_asked_every_second() {
        let mut pending = Pending::new();
        for _ in 0..FAST_CHECKS {
            let Next::Again {
                after, pending: next, ..
            } = step(pending, Answer::Unknown)
            else {
                panic!("nothing was learned, so nothing was decided");
            };
            assert_eq!(after, FAST_INTERVAL);
            pending = next;
        }
        assert_eq!(pending.unanswered(), FAST_CHECKS);
    }

    #[test]
    fn then_the_interval_doubles_to_its_cap() {
        let mut pending = Pending {
            unanswered: FAST_CHECKS,
        };
        let mut intervals = Vec::new();
        for _ in 0..6 {
            let Next::Again {
                after, pending: next, ..
            } = step(pending, Answer::Unknown)
            else {
                panic!("nothing was learned, so nothing was decided");
            };
            intervals.push(after.as_secs());
            pending = next;
        }
        assert_eq!(intervals, [2, 4, 8, 16, 30, 30]);
    }

    #[test]
    fn the_notice_is_given_once_at_the_end_of_the_first_minute() {
        let notices: Vec<u32> = (0..FAST_CHECKS + 5)
            .filter(|&unanswered| {
                matches!(
                    step(Pending { unanswered }, Answer::Unknown),
                    Next::Again {
                        notice: Some(STILL_CHECKING),
                        ..
                    }
                )
            })
            .collect();
        assert_eq!(notices, [FAST_CHECKS - 1]);
    }

    /// `jiyu ls --all` shows the reason, so each of the two says which it
    /// was.
    #[test]
    fn each_way_of_not_being_http_has_its_own_reason() {
        assert_eq!(NotHttp::SpeaksFirst.reason(), "speaks first, so it is not HTTP");
        assert_eq!(NotHttp::Answered.reason(), "answered, but not with HTTP");
    }

    #[test]
    fn a_count_that_cannot_grow_any_more_still_asks_again() {
        let pending = Pending { unanswered: u32::MAX };
        assert!(matches!(
            step(pending, Answer::Unknown),
            Next::Again {
                after: MAX_INTERVAL,
                ..
            }
        ));
    }
}
