use std::net::IpAddr;
use std::sync::Arc;

use jiyu_pki::ca::{self, BROWSER_ROOT_NAME, LEAF_LIFETIME, NETWORK_ROOT_NAME, ROOT_NAME};
use jiyu_pki::{Authority, Resolver};
use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::ServerCertVerifier;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{CertificateError, Error, RootCertStore};
use time::{Duration, OffsetDateTime};
use x509_parser::certificate::X509Certificate;
use x509_parser::extensions::{GeneralName, GeneralSubtree};
use x509_parser::oid_registry::{OID_EC_P256, OID_KEY_TYPE_EC_PUBLIC_KEY, OID_SIG_ECDSA_WITH_SHA256};
use x509_parser::x509::{X509Name, X509Version};

const INTERMEDIATE_NAME: &str = "jiyu Local Intermediate CA";
const STRICTEST_BROWSER_LEAF_LIMIT: Duration = Duration::days(47);
const MACHINE_TLDS: [&str; 2] = ["localhost", "test"];

struct Ca {
    dir: tempfile::TempDir,
    authority: Authority,
}

impl Ca {
    fn machine(tlds: &[&str]) -> Self {
        Self::made_by(|dir| ca::generate(dir, tlds))
    }

    fn network() -> Self {
        Self::made_by(ca::generate_network)
    }

    fn browser() -> Self {
        Self::made_by(ca::generate_browser)
    }

    fn made_by(make: impl FnOnce(&std::path::Path) -> Result<bool, jiyu_pki::CaError>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        assert!(make(dir.path()).unwrap());
        let authority = Authority::load(dir.path()).unwrap();
        Self { dir, authority }
    }

    fn root(&self) -> &CertificateDer<'static> {
        self.authority.root()
    }

    fn intermediate(&self) -> &CertificateDer<'static> {
        self.authority.intermediate()
    }

    fn issue(&self, host: &str) -> Issued {
        let asked_at = OffsetDateTime::now_utc();
        let leaf = self.authority.issue(host).unwrap();
        Issued {
            chain: leaf.key.cert.clone(),
            not_after: leaf.not_after,
            asked_at,
        }
    }
}

struct Issued {
    chain: Vec<CertificateDer<'static>>,
    not_after: OffsetDateTime,
    asked_at: OffsetDateTime,
}

fn parse<'a>(der: &'a CertificateDer<'_>) -> X509Certificate<'a> {
    let (rest, cert) = x509_parser::parse_x509_certificate(der).expect("an X.509 certificate");
    assert!(rest.is_empty(), "bytes after the certificate");
    cert
}

fn values(name: &X509Name<'_>, attribute: &str) -> Vec<String> {
    let found = match attribute {
        "CN" => name.iter_common_name().collect::<Vec<_>>(),
        "O" => name.iter_organization().collect(),
        other => panic!("no attribute {other}"),
    };
    found
        .into_iter()
        .map(|value| value.as_str().unwrap().to_owned())
        .collect()
}

fn general_name(name: &GeneralName<'_>) -> String {
    match name {
        GeneralName::DNSName(dns) => format!("dns:{dns}"),
        GeneralName::IPAddress(bytes) if bytes.len() == 4 || bytes.len() == 16 => {
            format!("ip:{}", ip(bytes))
        }
        GeneralName::IPAddress(bytes) => {
            let (addr, mask) = bytes.split_at(bytes.len() / 2);
            let prefix: u32 = mask.iter().map(|byte| byte.count_ones()).sum();
            format!("ip:{}/{prefix}", ip(addr))
        }
        other => format!("{other:?}"),
    }
}

fn ip(bytes: &[u8]) -> IpAddr {
    match bytes.len() {
        4 => <[u8; 4]>::try_from(bytes).unwrap().into(),
        16 => <[u8; 16]>::try_from(bytes).unwrap().into(),
        n => panic!("an address of {n} bytes"),
    }
}

fn subtrees(trees: Option<&Vec<GeneralSubtree<'_>>>) -> Vec<String> {
    trees.map_or_default(|trees| trees.iter().map(|tree| general_name(&tree.base)).collect())
}

fn subject_alternative_names(cert: &X509Certificate<'_>) -> Vec<String> {
    let san = cert
        .subject_alternative_name()
        .unwrap()
        .expect("a subject alternative name");
    assert!(
        !san.critical,
        "the subject is not empty, so the SAN is not critical"
    );
    san.value.general_names.iter().map(general_name).collect()
}

fn lifetime(cert: &X509Certificate<'_>) -> Duration {
    cert.validity().not_after.to_datetime() - cert.validity().not_before.to_datetime()
}

fn assert_p256_with_sha256(cert: &X509Certificate<'_>) {
    assert_eq!(cert.signature_algorithm.algorithm, OID_SIG_ECDSA_WITH_SHA256);
    assert_eq!(
        cert.tbs_certificate.signature.algorithm,
        OID_SIG_ECDSA_WITH_SHA256
    );
    let key = &cert.public_key().algorithm;
    assert_eq!(key.algorithm, OID_KEY_TYPE_EC_PUBLIC_KEY);
    let curve = key.parameters.as_ref().expect("a named curve").as_oid().unwrap();
    assert_eq!(curve, OID_EC_P256);
}

fn assert_ca(
    cert: &X509Certificate<'_>,
    common_name: &str,
    path_len: u32,
    permitted: &[&str],
    excluded: &[&str],
) {
    assert_eq!(cert.version(), X509Version::V3);
    assert_eq!(values(cert.subject(), "CN"), [common_name]);
    assert_eq!(values(cert.subject(), "O"), ["jiyu"]);

    let basic = cert.basic_constraints().unwrap().expect("basic constraints");
    assert!(
        basic.critical,
        "{common_name}: basic constraints must be critical"
    );
    assert!(basic.value.ca, "{common_name} is not a CA");
    assert_eq!(basic.value.path_len_constraint, Some(path_len), "{common_name}");

    let usage = cert.key_usage().unwrap().expect("key usage");
    assert!(usage.critical, "{common_name}: key usage must be critical");
    assert_eq!(
        usage.value.to_string(),
        "Key Cert Sign, CRL Sign",
        "{common_name}"
    );

    let constraints = cert.name_constraints().unwrap();
    if permitted.is_empty() && excluded.is_empty() {
        assert!(constraints.is_none(), "{common_name} has name constraints");
    } else {
        let constraints = constraints.expect("name constraints");
        assert!(
            constraints.critical,
            "{common_name}: name constraints must be critical"
        );
        assert_eq!(subtrees(constraints.value.permitted_subtrees.as_ref()), permitted);
        assert_eq!(subtrees(constraints.value.excluded_subtrees.as_ref()), excluded);
    }

    assert_p256_with_sha256(cert);
}

fn assert_hierarchy(ca: &Ca, root_name: &str, permitted: &[&str], excluded: &[&str]) {
    let root = parse(ca.root());
    let intermediate = parse(ca.intermediate());

    assert_ca(&root, root_name, 1, permitted, excluded);
    assert_eq!(root.issuer(), root.subject(), "the root is self-issued");

    assert_ca(&intermediate, INTERMEDIATE_NAME, 0, permitted, excluded);
    assert_eq!(intermediate.issuer(), root.subject());
    assert_eq!(lifetime(&intermediate), lifetime(&root));
    assert_eq!(intermediate.validity().not_after, root.validity().not_after);

    let now = OffsetDateTime::now_utc();
    assert!(root.validity().not_before.to_datetime() <= now);
    assert!(root.validity().not_after.to_datetime() > now + Duration::days(365));
}

fn assert_leaf(ca: &Ca, issued: &Issued, host: &str) {
    assert_eq!(
        issued.chain.len(),
        2,
        "the leaf and the intermediate, without the root"
    );
    assert_eq!(&issued.chain[1], ca.intermediate());
    let leaf = parse(&issued.chain[0]);
    let intermediate = parse(&issued.chain[1]);

    assert_eq!(leaf.version(), X509Version::V3);
    assert_eq!(leaf.issuer(), intermediate.subject());
    assert_eq!(
        values(leaf.subject(), "CN"),
        [host.chars().take(64).collect::<String>()]
    );
    let expected_san = match host.parse::<IpAddr>() {
        Ok(addr) => format!("ip:{addr}"),
        Err(_) => format!("dns:{host}"),
    };
    assert_eq!(subject_alternative_names(&leaf), [expected_san]);

    if let Some(basic) = leaf.basic_constraints().unwrap() {
        assert!(!basic.value.ca, "a leaf for {host} is a CA");
    }
    let usage = leaf.key_usage().unwrap().expect("key usage");
    assert!(usage.critical);
    assert_eq!(usage.value.to_string(), "Digital Signature");
    let extended = leaf
        .extended_key_usage()
        .unwrap()
        .expect("extended key usage")
        .value;
    assert!(extended.server_auth, "a leaf for {host} is not for TLS servers");
    assert!(
        !extended.any
            && !extended.client_auth
            && !extended.code_signing
            && !extended.email_protection
            && !extended.time_stamping
            && !extended.ocsp_signing
            && extended.other.is_empty(),
        "a leaf for {host} is for more than TLS servers: {extended:?}"
    );
    assert!(leaf.name_constraints().unwrap().is_none());

    let not_before = leaf.validity().not_before.to_datetime();
    let not_after = leaf.validity().not_after.to_datetime();
    assert!(
        not_before <= issued.asked_at,
        "a leaf for {host} is not valid yet"
    );
    assert_eq!(not_after.unix_timestamp(), issued.not_after.unix_timestamp());
    let left = not_after - issued.asked_at;
    assert!(
        left <= LEAF_LIFETIME + Duration::seconds(1) && left > LEAF_LIFETIME - Duration::minutes(1),
        "a leaf for {host} has {left} left"
    );
    assert_eq!(LEAF_LIFETIME, Duration::days(7));
    assert!(lifetime(&leaf) <= STRICTEST_BROWSER_LEAF_LIMIT);
    assert!(not_after <= intermediate.validity().not_after.to_datetime());

    assert_p256_with_sha256(&leaf);
}

fn at(moment: OffsetDateTime) -> UnixTime {
    UnixTime::since_unix_epoch(std::time::Duration::from_secs(
        u64::try_from(moment.unix_timestamp()).unwrap(),
    ))
}

fn verify(
    root: &CertificateDer<'static>,
    issued: &Issued,
    name: &str,
    moment: OffsetDateTime,
) -> Result<(), Error> {
    let mut roots = RootCertStore::empty();
    roots.add(root.clone()).unwrap();
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let verifier = WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider)
        .build()
        .unwrap();
    verifier
        .verify_server_cert(
            &issued.chain[0],
            &issued.chain[1..],
            &ServerName::try_from(name.to_owned()).unwrap(),
            &[],
            at(moment),
        )
        .map(|_| ())
}

fn verify_now(ca: &Ca, issued: &Issued, name: &str) -> Result<(), Error> {
    verify(ca.root(), issued, name, OffsetDateTime::now_utc())
}

fn not_for_this_name(result: &Result<(), Error>) -> bool {
    matches!(
        result,
        Err(Error::InvalidCertificate(
            CertificateError::NotValidForName | CertificateError::NotValidForNameContext { .. }
        ))
    )
}

fn outside_the_constraints(result: &Result<(), Error>) -> bool {
    matches!(result, Err(err) if format!("{err:?}").contains("NameConstraint"))
}

fn local_ca_permitted(tlds: &[&str]) -> Vec<String> {
    tlds.iter()
        .map(|tld| format!("dns:{tld}"))
        .chain(["ip:127.0.0.1/32".to_owned(), "ip:::1/128".to_owned()])
        .collect()
}

#[test]
fn the_machine_root_and_intermediate_vouch_for_jiyus_names_and_loopback_only() {
    for tlds in [&MACHINE_TLDS[..1], &MACHINE_TLDS[..]] {
        let ca = Ca::machine(tlds);
        let permitted = local_ca_permitted(tlds);
        let permitted: Vec<&str> = permitted.iter().map(String::as_str).collect();
        assert_hierarchy(&ca, ROOT_NAME, &permitted, &[]);

        let written: Vec<String> = ca::permitted(ca.dir.path())
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect();
        assert_eq!(
            written, permitted,
            "the record beside the CA says what its certificates say"
        );
    }
}

#[test]
fn a_leaf_names_exactly_the_host_it_was_issued_for() {
    let ca = Ca::machine(&["localhost"]);
    let long = format!("{}.{}.shop.localhost", "a".repeat(40), "b".repeat(40));
    for host in [
        "shop.localhost",
        "main.shop.localhost",
        "api.fix-cart.shop.localhost",
        long.as_str(),
    ] {
        let issued = ca.issue(host);
        assert_leaf(&ca, &issued, host);
        verify_now(&ca, &issued, host).unwrap_or_else(|err| panic!("{host}: {err:?}"));
    }
}

#[test]
fn a_leaf_verifies_for_its_own_name_and_fails_for_every_other() {
    let ca = Ca::machine(&["localhost"]);
    let issued = ca.issue("fix-cart.shop.localhost");
    verify_now(&ca, &issued, "fix-cart.shop.localhost").unwrap();
    verify_now(&ca, &issued, "FIX-CART.Shop.localhost").unwrap();
    for other in [
        "shop.localhost",
        "main.shop.localhost",
        "api.fix-cart.shop.localhost",
        "fix-cart.shop.test",
        "localhost",
        "127.0.0.1",
    ] {
        assert!(
            not_for_this_name(&verify_now(&ca, &issued, other)),
            "the leaf for fix-cart.shop.localhost verified for {other}"
        );
    }
}

#[test]
fn a_leaf_is_accepted_only_within_its_seven_days() {
    let ca = Ca::machine(&["localhost"]);
    let host = "main.shop.localhost";
    let issued = ca.issue(host);
    let now = OffsetDateTime::now_utc();

    verify(
        ca.root(),
        &issued,
        host,
        now + LEAF_LIFETIME - Duration::minutes(5),
    )
    .unwrap();
    let expired = verify(
        ca.root(),
        &issued,
        host,
        now + LEAF_LIFETIME + Duration::minutes(5),
    );
    assert!(
        matches!(
            expired,
            Err(Error::InvalidCertificate(
                CertificateError::Expired | CertificateError::ExpiredContext { .. }
            ))
        ),
        "{expired:?}"
    );
    let early = verify(ca.root(), &issued, host, now - Duration::hours(2));
    assert!(
        matches!(
            early,
            Err(Error::InvalidCertificate(
                CertificateError::NotValidYet | CertificateError::NotValidYetContext { .. }
            ))
        ),
        "{early:?}"
    );
}

#[test]
fn a_leaf_under_each_permitted_tld_verifies() {
    let ca = Ca::machine(&MACHINE_TLDS);
    for tld in MACHINE_TLDS {
        let host = format!("main.shop.{tld}");
        let issued = ca.issue(&host);
        assert_leaf(&ca, &issued, &host);
        verify_now(&ca, &issued, &host).unwrap_or_else(|err| panic!("{host}: {err:?}"));
    }
}

#[test]
fn loopback_addresses_get_an_ip_san_that_verifies() {
    let ca = Ca::machine(&["localhost"]);
    for addr in ["127.0.0.1", "::1"] {
        let issued = ca.issue(addr);
        assert_leaf(&ca, &issued, addr);
        verify_now(&ca, &issued, addr).unwrap_or_else(|err| panic!("{addr}: {err:?}"));
    }
}

#[test]
fn the_machine_ca_vouches_for_nothing_outside_its_names() {
    let ca = Ca::machine(&["localhost"]);
    for name in [
        "example.com",
        "main-shop.local",
        "printer.local",
        "shop.test",
        "localhost.example.com",
        "127.0.0.2",
        "192.168.1.10",
        "::2",
    ] {
        let result = verify_now(&ca, &ca.issue(name), name);
        assert!(
            outside_the_constraints(&result),
            "a leaf for {name} from the machine CA: {result:?}"
        );
    }
}

#[test]
fn the_network_ca_vouches_for_local_names_and_no_address() {
    let ca = Ca::network();
    assert_hierarchy(
        &ca,
        NETWORK_ROOT_NAME,
        &["dns:local"],
        &["ip:0.0.0.0/0", "ip:::/0"],
    );

    for host in ["main-shop.local", "fix-cart-shop.local"] {
        let issued = ca.issue(host);
        assert_leaf(&ca, &issued, host);
        verify_now(&ca, &issued, host).unwrap_or_else(|err| panic!("{host}: {err:?}"));
        assert!(not_for_this_name(&verify_now(&ca, &issued, "other.local")));
    }

    for name in [
        "main.shop.localhost",
        "example.com",
        "127.0.0.1",
        "::1",
        "192.168.1.10",
        "fe80::1",
    ] {
        let result = verify_now(&ca, &ca.issue(name), name);
        assert!(
            outside_the_constraints(&result),
            "a leaf for {name} from the network CA: {result:?}"
        );
    }
}

#[test]
fn the_network_root_is_not_the_machine_root() {
    let machine = Ca::machine(&["localhost"]);
    let network = Ca::network();
    let shared = network.issue("main-shop.local");
    assert!(
        verify(
            machine.root(),
            &shared,
            "main-shop.local",
            OffsetDateTime::now_utc()
        )
        .is_err()
    );
    let own = machine.issue("main.shop.localhost");
    assert!(
        verify(
            network.root(),
            &own,
            "main.shop.localhost",
            OffsetDateTime::now_utc()
        )
        .is_err()
    );
}

#[test]
fn the_browser_ca_has_no_name_constraints_and_its_leaves_are_the_same_kind() {
    let ca = Ca::browser();
    assert_hierarchy(&ca, BROWSER_ROOT_NAME, &[], &[]);
    for host in ["api.example.com", "auth.dev.example.org"] {
        let issued = ca.issue(host);
        assert_leaf(&ca, &issued, host);
        verify_now(&ca, &issued, host).unwrap_or_else(|err| panic!("{host}: {err:?}"));
        assert!(not_for_this_name(&verify_now(&ca, &issued, "evil.example.com")));
    }
}

#[test]
fn no_wildcard_is_ever_issued() {
    let dir = tempfile::tempdir().unwrap();
    ca::generate(dir.path(), &["localhost"]).unwrap();
    let resolver = Resolver::new(Authority::load(dir.path()).unwrap(), "localhost", |_| true);
    for host in ["*.localhost", "*.shop.localhost", "*.fix-cart.shop.localhost"] {
        assert!(resolver.leaf_for(host).is_none(), "a leaf was issued for {host}");
    }

    let leaf = resolver.leaf_for("main.shop.localhost").unwrap();
    let parsed = parse(&leaf.cert[0]);
    assert!(
        subject_alternative_names(&parsed)
            .iter()
            .all(|name| !name.contains('*')),
        "{:?}",
        subject_alternative_names(&parsed)
    );
}

#[test]
fn leaves_handed_out_in_the_handshake_are_the_ones_described() {
    let ca = Ca::machine(&["localhost"]);
    let resolver = Resolver::new(Authority::load(ca.dir.path()).unwrap(), "localhost", |_| true);
    let asked_at = OffsetDateTime::now_utc();
    let key = resolver.leaf_for("Main.Shop.localhost.").unwrap();
    let not_after = parse(&key.cert[0]).validity().not_after.to_datetime();
    let issued = Issued {
        chain: key.cert.clone(),
        not_after,
        asked_at,
    };
    assert_leaf(&ca, &issued, "main.shop.localhost");
    verify_now(&ca, &issued, "main.shop.localhost").unwrap();
}

#[test]
fn a_leaf_issued_again_is_a_new_certificate_with_a_new_key() {
    let ca = Ca::machine(&["localhost"]);
    let host = "main.shop.localhost";
    let first = ca.issue(host);
    let again = ca.issue(host);
    for issued in [&first, &again] {
        assert_leaf(&ca, issued, host);
        verify_now(&ca, issued, host).unwrap();
    }
    let (first, again) = (parse(&first.chain[0]), parse(&again.chain[0]));
    assert_ne!(first.raw_serial(), again.raw_serial());
    assert_ne!(first.public_key().raw, again.public_key().raw);
}

#[test]
fn a_renewed_ca_is_the_same_kind_and_trusts_none_of_the_old_leaves() {
    let ca = Ca::machine(&["localhost"]);
    let host = "main.shop.localhost";
    let old_root = ca.root().clone();
    let old_leaf = ca.issue(host);

    ca::renew(ca.dir.path(), &["localhost"]).unwrap();
    let renewed = Ca {
        authority: Authority::load(ca.dir.path()).unwrap(),
        dir: ca.dir,
    };
    assert_ne!(renewed.root(), &old_root);
    let permitted = local_ca_permitted(&["localhost"]);
    let permitted: Vec<&str> = permitted.iter().map(String::as_str).collect();
    assert_hierarchy(&renewed, ROOT_NAME, &permitted, &[]);
    assert_ne!(
        parse(renewed.root()).public_key().raw,
        parse(&old_root).public_key().raw
    );

    let new_leaf = renewed.issue(host);
    assert_leaf(&renewed, &new_leaf, host);
    verify_now(&renewed, &new_leaf, host).unwrap();
    let now = OffsetDateTime::now_utc();
    assert!(verify(renewed.root(), &old_leaf, host, now).is_err());
    assert!(verify(&old_root, &new_leaf, host, now).is_err());
}
