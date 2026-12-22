use std::fmt::Write as _;

use jiyu_core::compat;
use jiyu_core::devcmd::{self, DevCommands, PRESETS};
use jiyu_core::forward::{self, Forward};
use jiyu_core::health::Item;
use jiyu_core::login;
use jiyu_core::name::repo_name_from_remote;
use jiyu_core::proxy::origin_host;
use jiyu_core::reserve::port_of;
use jiyu_core::rewrite::project_of;
use jiyu_core::tld::Tld;
use proptest::collection::{btree_map, vec};
use proptest::prelude::*;

const TLDS: [&str; 3] = ["localhost", "test", "internal"];

const SIGNATURES: [(u16, &str); 4] = [
    (403, "server.allowedHosts"),
    (403, "Invalid Host header"),
    (403, "Blocked hosts:"),
    (400, "ALLOWED_HOSTS"),
];

fn host() -> impl Strategy<Value = String> {
    "[A-Za-z0-9-]{1,10}(\\.[A-Za-z0-9-]{1,10}){0,3}"
}

fn header_value() -> impl Strategy<Value = String> {
    (
        prop_oneof![Just(""), Just("http://"), Just("https://"), Just("HTTP://")],
        "\\PC{0,30}",
    )
        .prop_map(|(scheme, rest)| format!("{scheme}{rest}"))
}

fn percent_encoded(text: &str) -> String {
    text.bytes().fold(String::new(), |mut out, byte| {
        let _ = write!(out, "%{byte:02X}");
        out
    })
}

fn words(text: &str) -> Vec<String> {
    text.split_whitespace().map(str::to_owned).collect()
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 256, ..ProptestConfig::default() })]

    #[test]
    fn a_tld_is_read_exactly_when_it_is_one_jiyu_allows(text in "\\PC{0,12}") {
        let wanted = text.trim().trim_start_matches('.').to_ascii_lowercase();
        match text.parse::<Tld>() {
            Ok(tld) => prop_assert_eq!(tld.as_str(), wanted),
            Err(_) => prop_assert!(!TLDS.contains(&wanted.as_str())),
        }
    }

    #[test]
    fn a_tld_reads_back_whatever_its_case_dot_and_spaces(
        index in 0..TLDS.len(),
        upper in vec(any::<bool>(), 9),
        dot in any::<bool>(),
        pad in " {0,2}",
    ) {
        let cased: String = TLDS[index]
            .chars()
            .zip(&upper)
            .map(|(c, up)| if *up { c.to_ascii_uppercase() } else { c })
            .collect();
        let written = format!("{pad}{}{cased}{pad}", if dot { "." } else { "" });
        let tld: Tld = written.parse().unwrap();
        prop_assert_eq!(tld.as_str(), TLDS[index]);
        prop_assert_eq!(tld.to_string().parse::<Tld>(), Ok(tld));
    }

    #[test]
    fn the_host_of_an_origin_is_its_host_lowercased(
        https in any::<bool>(),
        host in host(),
        port in proptest::option::of(any::<u16>()),
        path in "(/[a-z0-9?=&]{0,8}){0,2}",
    ) {
        let scheme = if https { "https" } else { "http" };
        let port = port.map_or_default(|port| format!(":{port}"));
        let url = format!("{scheme}://{host}{port}{path}");
        prop_assert_eq!(origin_host(&url), Some(host.to_ascii_lowercase()));
    }

    #[test]
    fn any_origin_header_gives_a_lowercase_host_or_none(value in header_value()) {
        if let Some(host) = origin_host(&value) {
            prop_assert!(!host.is_empty());
            prop_assert!(!host.contains('/'));
            prop_assert_eq!(host.to_ascii_lowercase(), host);
        }
    }

    #[test]
    fn a_loopback_origin_declares_its_port(
        https in any::<bool>(),
        host in prop_oneof![Just("localhost"), Just("LocalHost"), Just("127.0.0.1"), Just("[::1]")],
        port in 1u16..,
        path in "(/[a-z]{0,6}){0,2}",
    ) {
        let scheme = if https { "https" } else { "http" };
        prop_assert_eq!(port_of(&format!("{scheme}://{host}:{port}{path}")), Some(port));
    }

    #[test]
    fn no_origin_declares_port_zero_or_a_host_off_loopback(value in header_value()) {
        if let Some(port) = port_of(&value) {
            prop_assert_ne!(port, 0);
            let lower = value.to_ascii_lowercase();
            prop_assert!(["localhost", "127.0.0.1", "::1"].iter().any(|host| lower.contains(host)));
        }
    }

    #[test]
    fn a_remote_names_its_repository_however_it_is_written(
        owner in "[a-z0-9-]{1,8}",
        repo in "[A-Za-z0-9_-]{1,12}",
        form in 0..4usize,
        git in any::<bool>(),
        slash in any::<bool>(),
    ) {
        let path = format!("{owner}/{repo}{}{}", if git { ".git" } else { "" }, if slash { "/" } else { "" });
        let url = match form {
            0 => format!("https://github.com/{path}"),
            1 => format!("git@github.com:{path}"),
            2 => format!("ssh://git@github.com/{path}"),
            _ => format!("/src/{path}"),
        };
        prop_assert_eq!(repo_name_from_remote(&url), Some(repo));
    }

    #[test]
    fn any_remote_names_one_path_segment_or_none(url in "\\PC{0,40}") {
        if let Some(name) = repo_name_from_remote(&url) {
            prop_assert!(!name.is_empty());
            prop_assert!(!name.contains(['/', ':']));
        }
    }

    #[test]
    fn a_name_belongs_to_the_project_just_before_its_tld(
        labels in vec("[a-z0-9-]{1,8}", 0..3),
        project in "[a-z0-9-]{1,8}",
        tld in 0..TLDS.len(),
        port in proptest::option::of(any::<u16>()),
    ) {
        let mut host = labels;
        host.push(project.clone());
        host.push(TLDS[tld].to_owned());
        let port = port.map_or_default(|port| format!(":{port}"));
        let host = format!("{}{port}", host.join("."));
        prop_assert_eq!(project_of(&host), Some(project.as_str()));
    }

    #[test]
    fn any_host_header_names_one_label_as_its_project_or_none(host in "\\PC{0,30}") {
        if let Some(project) = project_of(&host) {
            prop_assert!(!project.is_empty());
            prop_assert!(!project.contains(['.', ':']));
        }
    }

    #[test]
    fn the_origin_a_log_names_is_a_prefix_that_names_itself(url in header_value()) {
        let origin = forward::origin(&url);
        prop_assert!(url.starts_with(origin));
        prop_assert_eq!(forward::origin(origin), origin);
    }

    #[test]
    fn any_forward_table_sends_a_request_only_to_an_http_url(
        forwards in btree_map("\\PC{0,6}", header_value(), 0..4),
        path in "\\PC{0,20}",
    ) {
        if let Some(Forward::To(url)) = forward::target(&forwards, &path) {
            prop_assert!(url.to_ascii_lowercase().starts_with("http"));
        }
    }

    #[test]
    fn a_host_check_is_found_only_on_its_status_and_wherever_its_body_says_it(
        status in 100u16..600,
        body in vec(any::<u8>(), 0..200),
        signature in 0..SIGNATURES.len(),
        at in any::<prop::sample::Index>(),
    ) {
        if compat::detect(status, &body).is_some() {
            prop_assert!(compat::could_be_a_rejection(status));
        }
        let (rejected_with, needle) = SIGNATURES[signature];
        let mut carrying = body;
        let at = at.index(carrying.len() + 1);
        carrying.splice(at..at, needle.bytes());
        prop_assert!(compat::detect(rejected_with, &carrying).is_some());
    }

    #[test]
    fn an_item_is_named_by_its_own_name_and_nothing_else(text in "\\PC{0,20}") {
        if let Some(item) = Item::from_name(&text) {
            prop_assert_eq!(item.name(), text);
        }
    }

    #[test]
    fn a_registered_command_is_found_in_the_process_it_started(text in "\\PC{0,30}") {
        let disabled: Vec<String> = PRESETS.iter().map(|preset| (*preset).to_owned()).collect();
        let commands = DevCommands::new(&disabled, std::slice::from_ref(&text));
        let argv = words(&text);
        let expected = (!argv.is_empty()).then_some(text.as_str());
        prop_assert_eq!(commands.find(&[argv]), expected);
    }

    #[test]
    fn any_command_line_is_read_and_shown_without_growing(
        registered in vec("\\PC{0,20}", 0..3),
        lineage in vec(vec("\\PC{0,12}", 0..5), 0..3),
        command in "\\PC{0,30}",
    ) {
        let commands = DevCommands::new(&[], &registered);
        if let Some((step, _)) = commands.find_at(&lineage) {
            prop_assert!(step < lineage.len());
        }
        for argv in &lineage {
            prop_assert!(devcmd::shown(argv).len() <= argv.len());
        }
        prop_assert_eq!(devcmd::identity(&command).is_empty(), words(&command).is_empty());
    }

    #[test]
    fn a_login_state_of_any_text_comes_back_from_the_redirect(state in "\\PC{0,16}") {
        let location = format!(
            "https://auth.example.com/authorize?client_id=shop&redirect_uri=http%3A%2F%2Flocalhost%3A3000%2Fcallback&state={}",
            percent_encoded(&state)
        );
        prop_assert_eq!(login::login_started(&location, "http://localhost:3000"), Some(state));
    }

    #[test]
    fn any_redirect_is_read_without_panicking(location in "\\PC{0,60}", unified in header_value()) {
        let _ = login::login_started(&location, &unified);
    }
}

#[test]
fn every_item_is_read_back_by_its_name() {
    for item in Item::ALL {
        assert_eq!(Item::from_name(item.name()), Some(item));
    }
}
