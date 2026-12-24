//! `jiyu browser`: starts a Chromium-family browser on a profile of jiyu's
//! own, the one place external API domains are intercepted (ADR 0013,
//! ADR 0039).
//!
//! Everything that makes the interception work is on the browser's command
//! line: the profile, the proxy, and the key of the CA it accepts. Nothing
//! is added to the OS's or the everyday browser's trust stores.
#![allow(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "the CLI talks to the user on the terminal"
)]

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use jiyu_platform::browser::{Browsers, CHROMIUM};

use crate::tld::Tld;

/// Next to the unprivileged HTTP port (8480). Fixed, so that a browser left
/// open finds the daemon again after it restarts.
pub const PORT: u16 = 8481;

pub fn proxy_addr() -> String {
    format!("127.0.0.1:{PORT}")
}

/// In the data directory, so `jiyu uninstall` takes it with the rest.
pub fn profile_dir() -> anyhow::Result<PathBuf> {
    Ok(jiyu_platform::paths::data_dir()?.join("browser"))
}

pub fn ca_dir() -> anyhow::Result<PathBuf> {
    Ok(jiyu_platform::paths::data_dir()?.join("browser-ca"))
}

pub async fn run(url: Option<String>) -> anyhow::Result<ExitCode> {
    let socket = jiyu_platform::paths::control_socket()?;
    let Ok(status) = crate::client::status(&socket).await else {
        crate::report::error(format_args!(
            "The browser sends its HTTPS through the jiyu daemon, which is not running. {}",
            crate::silence::Cause::read().say()
        ));
        return Ok(ExitCode::FAILURE);
    };
    let Some(proxy) = status.browser_proxy else {
        crate::report::error(format!(
            "The running daemon does not listen on {} for the browser: another program holds it, \
             or the daemon is older than this jiyu. `jiyu doctor` says which, and names the \
             program; once it lets go, jiyu takes the port within seconds.",
            proxy_addr()
        ));
        return Ok(ExitCode::FAILURE);
    };
    let url = match url {
        Some(url) => Some(url),
        None => crate::commands::url_here().await?,
    };
    if let Some(warning) = unapproved_here().await {
        eprintln!("{warning}");
    }
    let launch = Launch {
        proxy,
        profile: profile_dir()?,
        ca: ca_dir()?,
        tld: crate::tld::current(),
        url,
    };
    match start(&jiyu_platform::browser::System, &launch) {
        Ok(said) => {
            println!("{said}");
            Ok(ExitCode::SUCCESS)
        }
        Err(said) => {
            crate::report::error(said);
            Ok(ExitCode::FAILURE)
        }
    }
}

/// Said when this project declares domains that stay untouched until it is
/// approved, which is the one surprise left once the browser is open.
async fn unapproved_here() -> Option<String> {
    let root = crate::approval::root(&std::env::current_dir().ok()?);
    let file = crate::approval::read(&root)?;
    if !file.needs_approval() || crate::approval::current().await.ok()?.approves(&file.project) {
        return None;
    }
    Some(format!(
        "! {} declares domains to intercept, and they go through untouched until it is approved; \
         `jiyu setup` shows it and asks.",
        file.path.display()
    ))
}

pub struct Launch {
    pub proxy: String,
    pub profile: PathBuf,
    pub ca: PathBuf,
    pub tld: Tld,
    pub url: Option<String>,
}

/// What was started, said for the user, or why nothing was.
pub fn start(browsers: &dyn Browsers, launch: &Launch) -> Result<String, String> {
    let Some(browser) = browsers.find() else {
        return Err(format!(
            "jiyu browser starts {}, and none of them is {}. \
             Safari and Firefox cannot be started with a profile, a proxy and a CA of their own, \
             so interception works in none of them. Install one of them and run `jiyu browser` again.",
            or_list(&CHROMIUM),
            jiyu_platform::browser::looked_in()
        ));
    };
    let pin = pin(&launch.ca).map_err(|err| format!("The browser's CA could not be made: {err:#}"))?;
    browsers
        .launch(&browser, &arguments(launch, &pin))
        .map_err(|err| format!("Starting {} failed: {err}", browser.name))?;
    Ok(format!(
        "Started {} on jiyu's own profile ({}). The domains an approved jiyu.toml declares under \
         `intercept` are intercepted there, and nowhere else.",
        browser.name,
        launch.profile.display()
    ))
}

/// Made here, without privileges, the first time it is needed; the daemon
/// reads it at the first domain it intercepts.
fn pin(dir: &Path) -> anyhow::Result<String> {
    jiyu_pki::ca::generate_browser(dir)?;
    Ok(jiyu_pki::Authority::load(dir)?.pin())
}

/// Chromium accepts the pinned key only together with a profile directory
/// of its own, so the trust ends where the profile does. Only HTTPS goes to
/// jiyu, and jiyu's own names never do.
pub fn arguments(launch: &Launch, pin: &str) -> Vec<String> {
    let mut args = vec![
        format!("--user-data-dir={}", launch.profile.display()),
        format!("--proxy-server=https={}", launch.proxy),
        format!("--proxy-bypass-list=*.{}", launch.tld),
        format!("--ignore-certificate-errors-spki-list={pin}"),
        "--no-first-run".to_owned(),
        "--no-default-browser-check".to_owned(),
    ];
    args.extend(launch.url.clone());
    args
}

fn or_list(names: &[&str]) -> String {
    match names.split_last() {
        Some((last, rest)) if !rest.is_empty() => format!("{}, or {last}", rest.join(", ")),
        Some((last, _)) => (*last).to_owned(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use jiyu_platform::browser::Installed;

    use super::*;

    #[derive(Default)]
    struct Fake {
        installed: Option<Installed>,
        launched: RefCell<Vec<(Installed, Vec<String>)>>,
    }

    impl Browsers for Fake {
        fn find(&self) -> Option<Installed> {
            self.installed.clone()
        }

        fn launch(&self, browser: &Installed, args: &[String]) -> std::io::Result<()> {
            self.launched.borrow_mut().push((browser.clone(), args.to_vec()));
            Ok(())
        }
    }

    fn chrome() -> Installed {
        Installed {
            name: "Google Chrome",
            app: "/Applications/Google Chrome.app".into(),
        }
    }

    fn launch(dir: &Path) -> Launch {
        Launch {
            proxy: proxy_addr(),
            profile: dir.join("browser"),
            ca: dir.join("browser-ca"),
            tld: Tld::default(),
            url: Some("https://main.shop.localhost".to_owned()),
        }
    }

    #[test]
    fn the_browser_gets_its_own_profile_proxy_and_ca_on_its_command_line() {
        let dir = tempfile::tempdir().unwrap();
        let fake = Fake {
            installed: Some(chrome()),
            ..Fake::default()
        };
        let launch = launch(dir.path());
        let said = start(&fake, &launch).unwrap();
        assert!(said.contains("Google Chrome"), "{said}");

        let pin = jiyu_pki::Authority::load(&launch.ca).unwrap().pin();
        let launched = fake.launched.borrow();
        let [(browser, args)] = launched.as_slice() else {
            panic!("started {launched:?}");
        };
        assert_eq!(*browser, chrome());
        assert_eq!(
            *args,
            [
                format!("--user-data-dir={}", dir.path().join("browser").display()),
                "--proxy-server=https=127.0.0.1:8481".to_owned(),
                "--proxy-bypass-list=*.localhost".to_owned(),
                format!("--ignore-certificate-errors-spki-list={pin}"),
                "--no-first-run".to_owned(),
                "--no-default-browser-check".to_owned(),
                "https://main.shop.localhost".to_owned(),
            ]
        );
    }

    #[test]
    fn the_ca_is_made_once_and_the_same_key_is_pinned_every_time() {
        let dir = tempfile::tempdir().unwrap();
        let fake = Fake {
            installed: Some(chrome()),
            ..Fake::default()
        };
        let mut launch = launch(dir.path());
        start(&fake, &launch).unwrap();
        launch.url = None;
        start(&fake, &launch).unwrap();
        let launched = fake.launched.borrow();
        let pins: Vec<&String> = launched
            .iter()
            .map(|(_, args)| {
                args.iter()
                    .find(|arg| arg.starts_with("--ignore-certificate-errors-spki-list="))
                    .unwrap()
            })
            .collect();
        assert_eq!(pins[0], pins[1]);
        assert!(
            launched[1].1.last().unwrap().starts_with("--"),
            "without a URL the browser opens as it is"
        );
    }

    #[test]
    fn without_a_chromium_browser_nothing_is_made_or_started() {
        let dir = tempfile::tempdir().unwrap();
        let fake = Fake::default();
        let launch = launch(dir.path());
        let said = start(&fake, &launch).unwrap_err();
        assert!(
            said.contains("Google Chrome, Chromium, Microsoft Edge, or Brave Browser"),
            "{said}"
        );
        assert!(
            said.contains(&format!(
                "none of them is {}.",
                jiyu_platform::browser::looked_in()
            )),
            "{said}"
        );
        assert_eq!(
            said.contains("/Applications"),
            cfg!(target_os = "macos"),
            "only macOS has /Applications to look in: {said}"
        );
        assert!(fake.launched.borrow().is_empty());
        assert!(
            !launch.ca.exists(),
            "no CA is made for a browser that is not there"
        );
    }

    #[test]
    fn the_profile_and_the_ca_are_in_the_data_directory() {
        let data = jiyu_platform::paths::data_dir().unwrap();
        assert!(profile_dir().unwrap().starts_with(&data));
        assert!(ca_dir().unwrap().starts_with(&data));
        assert_ne!(ca_dir().unwrap(), crate::ca::dir().unwrap());
    }

    #[test]
    fn without_a_browser_it_says_which_to_install() {
        let dir = tempfile::tempdir().unwrap();
        let said = start(&Fake::default(), &launch(dir.path())).unwrap_err();
        assert!(said.contains("Google Chrome"), "{said}");
        assert!(said.contains("run `jiyu browser` again"), "{said}");
    }
}
