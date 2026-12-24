use std::net::{Ipv4Addr, Ipv6Addr};
use std::path::Path;

use rustls::pki_types::CertificateDer;
use rustls::pki_types::pem::PemObject;
use x509_parser::certificate::X509Certificate;
use x509_parser::extensions::GeneralName;
use x509_parser::prelude::FromDer as _;

use crate::ca::{CaError, ROOT_NAME, permitted_scope, root_path};

const ORGANIZATION: &str = "jiyu";
const LOOPBACK: [&str; 2] = ["127.0.0.1/32", "::1/128"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Scope {
    names: Vec<String>,
    addresses: Vec<String>,
    constrained: bool,
}

impl Scope {
    pub fn tlds(&self) -> Option<&[String]> {
        (self.constrained && !self.names.is_empty()).then_some(self.names.as_slice())
    }

    pub fn said(&self) -> String {
        let names = match self.tlds() {
            Some(tlds) => {
                let tlds: Vec<String> = tlds.iter().map(|tld| format!(".{tld}")).collect();
                format!("names under {}", listed(&tlds))
            }
            None => "any name".to_owned(),
        };
        let addresses = if !self.constrained || self.addresses.is_empty() {
            "any IP address".to_owned()
        } else if self.is_loopback_only() {
            "the loopback addresses".to_owned()
        } else {
            listed(&self.addresses)
        };
        format!("{names} and for {addresses}")
    }

    fn is_loopback_only(&self) -> bool {
        let mut addresses: Vec<&str> = self.addresses.iter().map(String::as_str).collect();
        addresses.sort_unstable();
        let mut loopback = LOOPBACK;
        loopback.sort_unstable();
        addresses == loopback
    }

    fn is_exactly(&self, tlds: &[&str]) -> bool {
        let mut names: Vec<&str> = self.names.iter().map(String::as_str).collect();
        names.sort_unstable();
        let mut wanted = tlds.to_vec();
        wanted.sort_unstable();
        self.constrained && names == wanted && self.is_loopback_only()
    }
}

pub(crate) fn listed(items: &[String]) -> String {
    match items.split_last() {
        None => String::new(),
        Some((last, [])) => last.clone(),
        Some((last, rest)) => format!("{} and {last}", rest.join(", ")),
    }
}

#[derive(Debug)]
pub struct TrustableRoot {
    der: Vec<u8>,
    scope: Scope,
}

impl TrustableRoot {
    pub fn pem(&self) -> String {
        use base64::Engine as _;
        let encoded = base64::engine::general_purpose::STANDARD.encode(&self.der);
        let mut pem = "-----BEGIN CERTIFICATE-----\n".to_owned();
        for line in encoded.as_bytes().chunks(64) {
            pem.push_str(&String::from_utf8_lossy(line));
            pem.push('\n');
        }
        pem.push_str("-----END CERTIFICATE-----\n");
        pem
    }

    pub fn scope(&self) -> &Scope {
        &self.scope
    }
}

pub fn trustable(dir: &Path, tlds: &[&str]) -> Result<TrustableRoot, CaError> {
    let invalid = |reason: String| CaError::Invalid {
        dir: dir.to_owned(),
        reason,
    };
    let der = read(dir).map_err(invalid)?;
    let scope = check(&der, tlds).map_err(invalid)?;
    Ok(TrustableRoot { der, scope })
}

pub fn scope(dir: &Path) -> Option<Scope> {
    let der = read(dir).ok()?;
    let (_, certificate) = X509Certificate::from_der(&der).ok()?;
    scope_of(&certificate).ok()
}

fn read(dir: &Path) -> Result<Vec<u8>, String> {
    let path = root_path(dir);
    let bytes = std::fs::read(&path).map_err(|err| format!("reading {}: {err}", path.display()))?;
    CertificateDer::from_pem_slice(&bytes)
        .map(|der| der.to_vec())
        .map_err(|err| format!("{} holds no certificate: {err}", path.display()))
}

fn check(der: &[u8], tlds: &[&str]) -> Result<Scope, String> {
    let (rest, certificate) =
        X509Certificate::from_der(der).map_err(|err| format!("the root is not a certificate: {err}"))?;
    if !rest.is_empty() {
        return Err("the root has bytes after its certificate".to_owned());
    }
    let subject = certificate.subject();
    let common_names: Vec<_> = subject
        .iter_common_name()
        .map(|name| name.as_str().ok())
        .collect();
    let organizations: Vec<_> = subject
        .iter_organization()
        .map(|name| name.as_str().ok())
        .collect();
    if common_names != [Some(ROOT_NAME)] || organizations != [Some(ORGANIZATION)] {
        return Err(format!("the root is \"{subject}\", not jiyu's \"{ROOT_NAME}\""));
    }
    if subject.as_raw() != certificate.issuer().as_raw() {
        return Err("the root is not self-issued".to_owned());
    }
    signed_by_itself(&certificate)?;
    match certificate.basic_constraints() {
        Ok(Some(constraints)) if constraints.value.ca => {}
        _ => return Err("the root is not a CA certificate".to_owned()),
    }
    let scope = scope_of(&certificate)?;
    if !scope.is_exactly(tlds) {
        return Err(format!(
            "the root can vouch for {}, not only for {}",
            scope.said(),
            permitted_scope(tlds)
        ));
    }
    Ok(scope)
}

fn signed_by_itself(certificate: &X509Certificate<'_>) -> Result<(), String> {
    use aws_lc_rs::signature::{ECDSA_P256_SHA256_ASN1, UnparsedPublicKey};
    use x509_parser::oid_registry::OID_SIG_ECDSA_WITH_SHA256;

    if certificate.signature_algorithm.algorithm != OID_SIG_ECDSA_WITH_SHA256 {
        return Err(
            "the root is not signed with ECDSA P-256 and SHA-256, as jiyu signs its roots".to_owned(),
        );
    }
    UnparsedPublicKey::new(
        &ECDSA_P256_SHA256_ASN1,
        certificate.public_key().subject_public_key.data.as_ref(),
    )
    .verify(
        certificate.tbs_certificate.as_ref(),
        certificate.signature_value.data.as_ref(),
    )
    .map_err(|_| "the root is not signed by its own key".to_owned())
}

fn scope_of(certificate: &X509Certificate<'_>) -> Result<Scope, String> {
    let constraints = certificate
        .name_constraints()
        .map_err(|err| format!("the root's name constraints cannot be read: {err}"))?;
    let Some(permitted) = constraints.and_then(|c| c.value.permitted_subtrees.as_ref()) else {
        return Ok(Scope {
            names: Vec::new(),
            addresses: Vec::new(),
            constrained: false,
        });
    };
    let mut names = Vec::new();
    let mut addresses = Vec::new();
    for subtree in permitted {
        match &subtree.base {
            GeneralName::DNSName(name) => names.push((*name).to_owned()),
            GeneralName::IPAddress(bytes) => addresses.push(subnet(bytes)?),
            other => return Err(format!("the root's name constraints permit {other}")),
        }
    }
    Ok(Scope {
        names,
        addresses,
        constrained: !permitted.is_empty(),
    })
}

fn subnet(bytes: &[u8]) -> Result<String, String> {
    let ones = |mask: &[u8]| mask.iter().map(|byte| byte.count_ones()).sum::<u32>();
    match bytes.len() {
        8 => {
            let (address, mask) = bytes.split_at(4);
            let address: [u8; 4] = address.try_into().map_err(|_| "a malformed IPv4 subtree")?;
            Ok(format!("{}/{}", Ipv4Addr::from(address), ones(mask)))
        }
        32 => {
            let (address, mask) = bytes.split_at(16);
            let address: [u8; 16] = address.try_into().map_err(|_| "a malformed IPv6 subtree")?;
            Ok(format!("{}/{}", Ipv6Addr::from(address), ones(mask)))
        }
        n => Err(format!(
            "the root's name constraints hold an IP subtree of {n} bytes"
        )),
    }
}

#[cfg(test)]
mod tests {
    use rcgen::{
        BasicConstraints, CertificateParams, CidrSubnet, DistinguishedName, DnType, GeneralSubtree, IsCa,
        KeyPair, NameConstraints, PKCS_ECDSA_P256_SHA256,
    };

    use super::*;

    fn loopback() -> Vec<GeneralSubtree> {
        vec![
            GeneralSubtree::IpAddress(CidrSubnet::from_v4_prefix(Ipv4Addr::LOCALHOST.octets(), 32)),
            GeneralSubtree::IpAddress(CidrSubnet::from_v6_prefix(Ipv6Addr::LOCALHOST.octets(), 128)),
        ]
    }

    fn dns(names: &[&str]) -> Vec<GeneralSubtree> {
        names
            .iter()
            .map(|name| GeneralSubtree::DnsName((*name).to_owned()))
            .chain(loopback())
            .collect()
    }

    fn certificate(common_name: &str, ca: bool, permitted: Vec<GeneralSubtree>) -> Vec<u8> {
        let mut params = CertificateParams::default();
        let mut name = DistinguishedName::new();
        name.push(DnType::CommonName, common_name);
        name.push(DnType::OrganizationName, ORGANIZATION);
        params.distinguished_name = name;
        if ca {
            params.is_ca = IsCa::Ca(BasicConstraints::Constrained(1));
        }
        if !permitted.is_empty() {
            params.name_constraints = Some(NameConstraints {
                permitted_subtrees: permitted,
                excluded_subtrees: Vec::new(),
            });
        }
        let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
        params.self_signed(&key).unwrap().der().to_vec()
    }

    fn in_dir(der: &[u8]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let pem = TrustableRoot {
            der: der.to_vec(),
            scope: Scope {
                names: Vec::new(),
                addresses: Vec::new(),
                constrained: false,
            },
        }
        .pem();
        std::fs::write(root_path(dir.path()), pem).unwrap();
        dir
    }

    #[test]
    fn jiyus_own_root_is_handed_over_with_the_scope_it_carries() {
        let dir = tempfile::tempdir().unwrap();
        crate::ca::generate(dir.path(), &["localhost"]).unwrap();
        let root = trustable(dir.path(), &["localhost"]).unwrap();
        assert_eq!(root.scope().said(), permitted_scope(&["localhost"]));
        assert_eq!(
            root.pem(),
            std::fs::read_to_string(root_path(dir.path()))
                .unwrap()
                .replace("\r\n", "\n")
        );
        assert_eq!(scope(dir.path()).as_ref(), Some(root.scope()));
    }

    #[test]
    fn the_scope_comes_from_the_certificate_not_from_the_record_beside_it() {
        let dir = tempfile::tempdir().unwrap();
        crate::ca::generate(dir.path(), &["test"]).unwrap();
        std::fs::write(
            dir.path().join("permitted"),
            "dns:localhost\nip:127.0.0.1/32\nip:::1/128\n",
        )
        .unwrap();
        assert!(trustable(dir.path(), &["localhost"]).is_err());
        let root = trustable(dir.path(), &["test"]).unwrap();
        assert_eq!(
            root.scope().said(),
            "names under .test and for the loopback addresses"
        );
    }

    #[test]
    fn a_root_without_name_constraints_is_refused() {
        let dir = in_dir(&certificate(ROOT_NAME, true, Vec::new()));
        let err = trustable(dir.path(), &["localhost"]).unwrap_err().to_string();
        assert!(err.contains("any name and for any IP address"), "{err}");
        assert_eq!(
            scope(dir.path()).and_then(|s| s.tlds().map(<[String]>::to_vec)),
            None
        );
    }

    #[test]
    fn a_root_for_another_or_a_wider_tld_is_refused() {
        for permitted in [dns(&["com"]), dns(&["localhost", "com"]), dns(&[""])] {
            let dir = in_dir(&certificate(ROOT_NAME, true, permitted));
            let err = trustable(dir.path(), &["localhost"]).unwrap_err().to_string();
            assert!(err.contains("not only for names under .localhost"), "{err}");
        }
    }

    #[test]
    fn a_root_open_to_more_addresses_than_loopback_is_refused() {
        let mut permitted = dns(&["localhost"]);
        permitted.push(GeneralSubtree::IpAddress(CidrSubnet::from_v4_prefix(
            [127, 0, 0, 0],
            8,
        )));
        let dir = in_dir(&certificate(ROOT_NAME, true, permitted));
        let err = trustable(dir.path(), &["localhost"]).unwrap_err().to_string();
        assert!(err.contains("127.0.0.0/8"), "{err}");

        let only_names = vec![GeneralSubtree::DnsName("localhost".to_owned())];
        let dir = in_dir(&certificate(ROOT_NAME, true, only_names));
        let err = trustable(dir.path(), &["localhost"]).unwrap_err().to_string();
        assert!(err.contains("any IP address"), "{err}");
    }

    #[test]
    fn a_certificate_that_is_not_a_ca_is_refused() {
        let dir = in_dir(&certificate(ROOT_NAME, false, dns(&["localhost"])));
        let err = trustable(dir.path(), &["localhost"]).unwrap_err().to_string();
        assert!(err.contains("not a CA"), "{err}");
    }

    #[test]
    fn a_root_that_constrains_only_addresses_vouches_for_any_name() {
        let dir = in_dir(&certificate(ROOT_NAME, true, loopback()));
        let scope = scope(dir.path()).expect("the root is read");
        assert_eq!(scope.tlds(), None);
        assert!(scope.said().starts_with("any name"), "{}", scope.said());
        let err = trustable(dir.path(), &["localhost"]).unwrap_err().to_string();
        assert!(err.contains("any name"), "{err}");
    }

    #[test]
    fn a_certificate_that_says_outright_it_is_not_a_ca_is_refused() {
        let mut params = CertificateParams::default();
        let mut name = DistinguishedName::new();
        name.push(DnType::CommonName, ROOT_NAME);
        name.push(DnType::OrganizationName, ORGANIZATION);
        params.distinguished_name = name;
        params.is_ca = IsCa::ExplicitNoCa;
        params.name_constraints = Some(NameConstraints {
            permitted_subtrees: dns(&["localhost"]),
            excluded_subtrees: Vec::new(),
        });
        let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
        let dir = in_dir(params.self_signed(&key).unwrap().der());
        let err = trustable(dir.path(), &["localhost"]).unwrap_err().to_string();
        assert!(err.contains("not a CA"), "{err}");
    }

    #[test]
    fn a_root_by_another_name_is_refused() {
        for name in [
            "Someone Else's Root",
            "jiyu Local Root CA 2",
            crate::ca::NETWORK_ROOT_NAME,
        ] {
            let dir = in_dir(&certificate(name, true, dns(&["localhost"])));
            let err = trustable(dir.path(), &["localhost"]).unwrap_err().to_string();
            assert!(err.contains(ROOT_NAME), "{err}");
        }
    }

    #[test]
    fn a_root_signed_by_another_key_is_refused() {
        let mut params = CertificateParams::default();
        let mut name = DistinguishedName::new();
        name.push(DnType::CommonName, ROOT_NAME);
        name.push(DnType::OrganizationName, ORGANIZATION);
        params.distinguished_name = name;
        params.is_ca = IsCa::Ca(BasicConstraints::Constrained(1));
        params.name_constraints = Some(NameConstraints {
            permitted_subtrees: dns(&["localhost"]),
            excluded_subtrees: Vec::new(),
        });
        let own = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
        let other = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
        let der = params
            .signed_by(&own, &rcgen::Issuer::from_params(&params, &other))
            .unwrap()
            .der()
            .to_vec();
        let (_, parsed) = X509Certificate::from_der(&der).unwrap();
        assert_eq!(parsed.subject().as_raw(), parsed.issuer().as_raw());

        let dir = in_dir(&der);
        let err = trustable(dir.path(), &["localhost"]).unwrap_err().to_string();
        assert!(err.contains("not signed by its own key"), "{err}");

        let dir = in_dir(&certificate(ROOT_NAME, true, dns(&["localhost"])));
        assert!(trustable(dir.path(), &["localhost"]).is_ok());
    }

    #[test]
    fn a_root_signed_another_way_than_jiyus_is_refused() {
        let mut params = CertificateParams::default();
        let mut name = DistinguishedName::new();
        name.push(DnType::CommonName, ROOT_NAME);
        name.push(DnType::OrganizationName, ORGANIZATION);
        params.distinguished_name = name;
        params.is_ca = IsCa::Ca(BasicConstraints::Constrained(1));
        params.name_constraints = Some(NameConstraints {
            permitted_subtrees: dns(&["localhost"]),
            excluded_subtrees: Vec::new(),
        });
        let key = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P384_SHA384).unwrap();
        let der = params.self_signed(&key).unwrap().der().to_vec();
        let dir = in_dir(&der);
        let err = trustable(dir.path(), &["localhost"]).unwrap_err().to_string();
        assert!(err.contains("ECDSA P-256 and SHA-256"), "{err}");
    }

    #[test]
    fn what_is_not_a_certificate_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        assert!(trustable(dir.path(), &["localhost"]).is_err());
        std::fs::write(root_path(dir.path()), "not a certificate").unwrap();
        assert!(trustable(dir.path(), &["localhost"]).is_err());
        assert_eq!(scope(dir.path()), None);
    }

    #[test]
    fn a_root_for_two_tlds_is_trusted_for_both_in_either_order_and_not_for_one() {
        let dir = in_dir(&certificate(ROOT_NAME, true, dns(&["localhost", "test"])));
        assert!(trustable(dir.path(), &["localhost", "test"]).is_ok());
        assert!(trustable(dir.path(), &["test", "localhost"]).is_ok());
        assert!(trustable(dir.path(), &["localhost"]).is_err());
    }

    #[test]
    fn a_list_reads_as_a_sentence() {
        let items = |names: &[&str]| names.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>();
        assert_eq!(listed(&items(&[])), "");
        assert_eq!(listed(&items(&["a"])), "a");
        assert_eq!(listed(&items(&["a", "b"])), "a and b");
        assert_eq!(listed(&items(&["a", "b", "c"])), "a, b and c");
    }

    #[test]
    fn a_root_with_bytes_after_its_certificate_is_refused() {
        let mut der = certificate(ROOT_NAME, true, dns(&["localhost"]));
        der.push(0);
        let err = check(&der, &["localhost"]).unwrap_err();
        assert!(err.contains("bytes after its certificate"), "{err}");
    }

    #[test]
    fn a_root_issued_by_another_name_is_refused() {
        let other_key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
        let mut other = CertificateParams::default();
        let mut other_name = DistinguishedName::new();
        other_name.push(DnType::CommonName, "Someone Else");
        other.distinguished_name = other_name;
        other.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let issuer = rcgen::Issuer::from_params(&other, &other_key);

        let mut params = CertificateParams::default();
        let mut name = DistinguishedName::new();
        name.push(DnType::CommonName, ROOT_NAME);
        name.push(DnType::OrganizationName, ORGANIZATION);
        params.distinguished_name = name;
        params.is_ca = IsCa::Ca(BasicConstraints::Constrained(1));
        params.name_constraints = Some(NameConstraints {
            permitted_subtrees: dns(&["localhost"]),
            excluded_subtrees: Vec::new(),
        });
        let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
        let der = params.signed_by(&key, &issuer).unwrap().der().to_vec();

        let err = check(&der, &["localhost"]).unwrap_err();
        assert!(err.contains("not self-issued"), "{err}");
    }
}
