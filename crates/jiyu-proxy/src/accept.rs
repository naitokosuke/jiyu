use std::fmt::Display;
use std::future::Future;
use std::io;
use std::time::Duration;

use tokio::time::Instant;

const FIRST_PAUSE: Duration = Duration::from_millis(20);
const LONGEST_PAUSE: Duration = Duration::from_millis(500);
const QUIET: Duration = Duration::from_secs(60);

#[derive(Debug, Default)]
pub struct Patience {
    warned: Option<Instant>,
}

impl Patience {
    pub async fn accept<T, D, F>(&mut self, mut accept: impl FnMut() -> F, addr: impl Fn() -> D) -> T
    where
        F: Future<Output = io::Result<T>>,
        D: Display,
    {
        let mut failures = 0u32;
        loop {
            match accept().await {
                Ok(accepted) => {
                    if failures > 0 {
                        recovered(&addr(), failures);
                    }
                    return accepted;
                }
                Err(err) if is_transient(&err) => {
                    tracing::debug!(addr = %addr(), %err, "a connection was gone before it could be accepted; jiyu goes on accepting the next one");
                }
                Err(err) => {
                    if self.warned.is_none_or(|warned| warned.elapsed() >= QUIET) {
                        self.warned = Some(Instant::now());
                        tracing::warn!(addr = %addr(), %err, "accepting a connection on this address failed; jiyu pauses briefly between attempts and says so at most once a minute while it goes on");
                    }
                    tokio::time::sleep(pause_after(failures)).await;
                    failures = failures.saturating_add(1);
                }
            }
        }
    }
}

#[cold]
fn recovered(addr: &dyn Display, failures: u32) {
    tracing::debug!(%addr, failures, "a connection was accepted after failed attempts");
}

fn is_transient(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::ConnectionAborted | io::ErrorKind::ConnectionReset | io::ErrorKind::Interrupted
    ) || err.raw_os_error() == Some(libc::EPROTO)
}

fn pause_after(failures: u32) -> Duration {
    FIRST_PAUSE
        .saturating_mul(1 << failures.min(5))
        .min(LONGEST_PAUSE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pause_grows_from_tens_of_milliseconds_to_a_cap() {
        let pauses: Vec<_> = (0..8).map(pause_after).collect();
        assert_eq!(pauses[0], FIRST_PAUSE);
        assert!(pauses.windows(2).all(|pair| pair[0] <= pair[1]));
        assert_eq!(pauses[7], LONGEST_PAUSE);
        assert_eq!(pause_after(u32::MAX), LONGEST_PAUSE);
    }

    #[test]
    fn only_per_connection_errors_are_retried_at_once() {
        for transient in [libc::ECONNABORTED, libc::ECONNRESET, libc::EPROTO, libc::EINTR] {
            assert!(
                is_transient(&io::Error::from_raw_os_error(transient)),
                "{transient}"
            );
        }
        for repeating in [libc::EMFILE, libc::ENFILE, libc::ENOBUFS, libc::ENOMEM] {
            assert!(
                !is_transient(&io::Error::from_raw_os_error(repeating)),
                "{repeating}"
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_run_of_failures_pauses_between_attempts_and_ends_at_the_first_success() {
        let mut attempts = 0;
        let started = tokio::time::Instant::now();
        let accepted = Patience::default()
            .accept(
                || {
                    attempts += 1;
                    let result = if attempts <= 4 {
                        Err(io::Error::from_raw_os_error(libc::EMFILE))
                    } else {
                        Ok(attempts)
                    };
                    std::future::ready(result)
                },
                || "127.0.0.1:80",
            )
            .await;
        assert_eq!(accepted, 5);
        assert_eq!(started.elapsed(), Duration::from_millis(20 + 40 + 80 + 160));
    }

    #[tokio::test(start_paused = true)]
    async fn a_connection_gone_before_accept_is_followed_by_another_attempt_at_once() {
        let mut attempts = 0;
        let started = tokio::time::Instant::now();
        Patience::default()
            .accept(
                || {
                    attempts += 1;
                    let result = if attempts == 1 {
                        Err(io::Error::from(io::ErrorKind::ConnectionAborted))
                    } else {
                        Ok(())
                    };
                    std::future::ready(result)
                },
                || "127.0.0.1:80",
            )
            .await;
        assert_eq!(attempts, 2);
        assert_eq!(started.elapsed(), Duration::ZERO);
    }

    #[tokio::test(start_paused = true)]
    async fn failures_that_come_back_within_a_minute_are_not_warned_about_again() {
        let mut patience = Patience::default();
        let fail_once = async |patience: &mut Patience| {
            let mut failed = false;
            patience
                .accept(
                    || {
                        let result = if failed {
                            Ok(())
                        } else {
                            Err(io::Error::from_raw_os_error(libc::EMFILE))
                        };
                        failed = true;
                        std::future::ready(result)
                    },
                    || "127.0.0.1:80",
                )
                .await;
            patience.warned
        };
        let first = fail_once(&mut patience).await;
        assert!(first.is_some());
        tokio::time::advance(QUIET / 2).await;
        assert_eq!(fail_once(&mut patience).await, first);
        tokio::time::advance(QUIET).await;
        assert_ne!(fail_once(&mut patience).await, first);
    }

    #[derive(Clone, Default)]
    struct Lines(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for Lines {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn logged_after(failures_first: u32) -> String {
        crate::logged::callsites_first_hit_on_other_threads_ask_every_subscriber();
        let lines = Lines::default();
        let writer = lines.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(move || writer.clone())
            .with_max_level(tracing::Level::DEBUG)
            .with_ansi(false)
            .finish();
        tracing::subscriber::with_default(subscriber, || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .start_paused(true)
                .build()
                .unwrap();
            runtime.block_on(async {
                let mut attempts = 0;
                Patience::default()
                    .accept(
                        || {
                            attempts += 1;
                            std::future::ready(if attempts <= failures_first {
                                Err(io::Error::from_raw_os_error(libc::EMFILE))
                            } else {
                                Ok(())
                            })
                        },
                        || "127.0.0.1:80",
                    )
                    .await;
            });
        });
        let bytes = lines
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        String::from_utf8(bytes).unwrap()
    }

    #[test]
    fn a_success_after_failures_is_logged_once_with_their_count_and_a_first_success_is_not() {
        let recovered = "a connection was accepted after failed attempts";
        assert!(!logged_after(0).contains(recovered));
        let after_two = logged_after(2);
        assert_eq!(after_two.matches(recovered).count(), 1, "{after_two}");
        assert!(after_two.contains("failures=2"), "{after_two}");
    }
}
