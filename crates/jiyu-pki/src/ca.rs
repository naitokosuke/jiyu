//! The machine's CA: a name-constrained root and intermediate (ADR 0015),
//! and leaf certificates issued by the intermediate (ADR 0004).

use std::fs::{self, File};
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rcgen::{
    BasicConstraints, CertificateParams, CidrSubnet, DistinguishedName, DnType, ExtendedKeyUsagePurpose,
    GeneralSubtree, IsCa, Issuer, KeyPair, KeyUsagePurpose, NameConstraints, PKCS_ECDSA_P256_SHA256,
    PublicKeyData as _,
};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::sign::CertifiedKey;
use time::{Duration, OffsetDateTime};

const ROOT_FILE: &str = "root.pem";
const INTERMEDIATE_FILE: &str = "intermediate.pem";
const INTERMEDIATE_KEY_FILE: &str = "intermediate.key";
/// The intermediate's key as the Secure Enclave wrapped it (ADR 0043), in
/// place of [`INTERMEDIATE_KEY_FILE`] on a Mac that has one.
const INTERMEDIATE_ENCLAVE_FILE: &str = "intermediate.enclave";
/// What the CA was made to vouch for, so that a CA made by an older jiyu —
/// which vouched for more — can be told apart from one made by this jiyu.
const PERMITTED_FILE: &str = "permitted";
const LOCK_FILE: &str = "lock";

pub const ROOT_NAME: &str = "jiyu Local Root CA";
pub const NETWORK_ROOT_NAME: &str = "jiyu Network Root CA";
pub const BROWSER_ROOT_NAME: &str = "jiyu Browser Root CA";
const NETWORK_TLD: &str = "local";
const INTERMEDIATE_NAME: &str = "jiyu Local Intermediate CA";

/// Lifetime of the root and the intermediate. The intermediate lives as long
/// as the root, because the root's key is gone and cannot sign a new one (ADR 0015).
const CA_LIFETIME: Duration = Duration::days(3650);

pub const LEAF_LIFETIME: Duration = Duration::days(7);

#[derive(Debug, thiserror::Error)]
pub enum CaError {
    #[error("no CA in {0}; `jiyu init` creates one")]
    Missing(PathBuf),
    #[error("reading or writing {path}: {source}")]
    Io { path: PathBuf, source: io::Error },
    #[error("creating a certificate failed: {0}")]
    Certificate(#[from] rcgen::Error),
    #[error("the CA files in {dir} are unusable: {reason}")]
    Invalid { dir: PathBuf, reason: String },
}

/// Only the root certificate, the intermediate certificate, and the
/// intermediate's key are written. The root's key never leaves this
/// function, so nothing can later sign an unconstrained intermediate. The
/// intermediate's key is made in the Secure Enclave where there is one, and
/// what is written is then a blob only this Mac's enclave can use.
pub fn generate(dir: &Path, tlds: &[&str]) -> Result<bool, CaError> {
    unless_there(dir, || {
        make(
            dir,
            ROOT_NAME,
            name_constraints(tlds),
            &permitted_list(tlds),
            &CaKey::generate()?,
        )
    })
}

pub fn renew(dir: &Path, tlds: &[&str]) -> Result<(), CaError> {
    let _lock = lock(dir)?;
    remove(dir).map_err(|(file, source)| CaError::Io {
        path: dir.join(file),
        source,
    })?;
    make(
        dir,
        ROOT_NAME,
        name_constraints(tlds),
        &permitted_list(tlds),
        &CaKey::generate()?,
    )
}

#[cfg(test)]
pub(crate) fn generate_with_the_key_in_a_file(dir: &Path, tlds: &[&str]) -> Result<bool, CaError> {
    unless_there(dir, || {
        let key = CaKey::File(Box::new(KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)?));
        make(
            dir,
            ROOT_NAME,
            name_constraints(tlds),
            &permitted_list(tlds),
            &key,
        )
    })
}

fn unless_there(dir: &Path, make: impl FnOnce() -> Result<(), CaError>) -> Result<bool, CaError> {
    let _lock = lock(dir)?;
    if exists(dir) {
        return Ok(false);
    }
    make()?;
    Ok(true)
}

fn lock(dir: &Path) -> Result<File, CaError> {
    jiyu_platform::private::create_dir(dir).map_err(at(dir))?;
    let path = dir.join(LOCK_FILE);
    let file = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(jiyu_platform::private::FILE_MODE)
        .open(&path)
        .map_err(at(&path))?;
    file.lock().map_err(at(&path))?;
    Ok(file)
}

/// The CA for the names shared on the local network (ADR 0034), made the
/// same way as the machine's but vouching for `local` and nothing else. It
/// never enters this machine's trust store: only the devices the user
/// installs it on trust it, which keeps the machine's own root out of the
/// Bonjour namespace (ADR 0015).
pub fn generate_network(dir: &Path) -> Result<bool, CaError> {
    unless_there(dir, || make_network(dir))
}

fn make_network(dir: &Path) -> Result<(), CaError> {
    let constraints = NameConstraints {
        permitted_subtrees: vec![GeneralSubtree::DnsName(NETWORK_TLD.to_owned())],
        // A constraint on DNS names alone leaves every IP address open.
        excluded_subtrees: vec![
            GeneralSubtree::IpAddress(CidrSubnet::from_v4_prefix([0; 4], 0)),
            GeneralSubtree::IpAddress(CidrSubnet::from_v6_prefix([0; 16], 0)),
        ],
    };
    make(
        dir,
        NETWORK_ROOT_NAME,
        constraints,
        &format!("dns:{NETWORK_TLD}\n"),
        &CaKey::generate()?,
    )
}

/// The CA of the external API domains intercepted in the browser `jiyu
/// browser` starts (ADR 0013, ADR 0039). It vouches for any name, which is
/// why no trust store ever holds it: that browser alone accepts it, by the
/// key [`Authority::pin`] names on its command line.
pub fn generate_browser(dir: &Path) -> Result<bool, CaError> {
    unless_there(dir, || {
        let none = NameConstraints {
            permitted_subtrees: Vec::new(),
            excluded_subtrees: Vec::new(),
        };
        make(dir, BROWSER_ROOT_NAME, none, "", &CaKey::generate()?)
    })
}

fn make(
    dir: &Path,
    root_name: &str,
    constraints: NameConstraints,
    permitted: &str,
    intermediate_key: &CaKey,
) -> Result<(), CaError> {
    let now = OffsetDateTime::now_utc();

    let root_key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)?;
    let root_params = ca_params(root_name, 1, constraints.clone(), now);
    let root = root_params.self_signed(&root_key)?;

    let mut intermediate_params = ca_params(INTERMEDIATE_NAME, 0, constraints, now);
    intermediate_params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    let intermediate =
        intermediate_params.signed_by(intermediate_key, &Issuer::from_params(&root_params, &root_key))?;
    drop(root_key);

    let unused = match intermediate_key {
        CaKey::Enclave(key) => {
            write(&dir.join(INTERMEDIATE_ENCLAVE_FILE), key.blob())?;
            dir.join(INTERMEDIATE_KEY_FILE)
        }
        CaKey::File(key) => {
            write(&dir.join(INTERMEDIATE_KEY_FILE), key.serialize_pem().as_bytes())?;
            dir.join(INTERMEDIATE_ENCLAVE_FILE)
        }
    };
    match fs::remove_file(&unused) {
        Err(err) if err.kind() != io::ErrorKind::NotFound => return Err(at(&unused)(err)),
        _ => {}
    }
    write(&dir.join(INTERMEDIATE_FILE), intermediate.pem().as_bytes())?;
    write(&dir.join(PERMITTED_FILE), permitted.as_bytes())?;
    // Written last: its presence means the CA is complete.
    write(&dir.join(ROOT_FILE), root.pem().as_bytes())?;
    Ok(())
}

pub fn permitted(dir: &Path) -> Option<String> {
    fs::read_to_string(dir.join(PERMITTED_FILE)).ok()
}

pub fn permitted_tlds(dir: &Path) -> Option<Vec<String>> {
    crate::root::scope(dir)?.tlds().map(<[String]>::to_vec)
}

/// A CA that vouches for more is not wrong in a way that breaks anything,
/// so it keeps working; `jiyu doctor` says it can be narrowed.
pub fn permits_only(dir: &Path, tlds: &[&str]) -> bool {
    crate::root::trustable(dir, tlds).is_ok()
}

/// The same scope, said the way someone being asked to trust the root needs
/// to hear it.
///
/// It is built from the `tlds` the constraints are built from, so that the
/// sentence a user answers yes to cannot name a power the CA does not have.
/// The hand-written sentence this replaces in `jiyu init` went on offering
/// `.local` after ADR 0015 took that namespace out of the CA's reach, which
/// is the one direction a consent prompt must never drift.
pub fn permitted_scope(tlds: &[&str]) -> String {
    let names: Vec<String> = tlds.iter().map(|tld| format!(".{tld}")).collect();
    if names.is_empty() {
        return "the loopback addresses".to_owned();
    }
    format!(
        "names under {} and for the loopback addresses",
        crate::root::listed(&names)
    )
}

fn permitted_list(tlds: &[&str]) -> String {
    let mut lines: Vec<String> = tlds.iter().map(|tld| format!("dns:{tld}")).collect();
    lines.push("ip:127.0.0.1/32".to_owned());
    lines.push("ip:::1/128".to_owned());
    lines.join("\n") + "\n"
}

pub fn exists(dir: &Path) -> bool {
    dir.join(ROOT_FILE).is_file()
}

pub fn root_path(dir: &Path) -> PathBuf {
    dir.join(ROOT_FILE)
}

/// Takes the CA out of `dir`. A file already gone is not an error, so a
/// removal cut short can be run again; the one that failed is named.
pub fn remove(dir: &Path) -> Result<(), (&'static str, io::Error)> {
    for file in [
        ROOT_FILE,
        INTERMEDIATE_FILE,
        INTERMEDIATE_KEY_FILE,
        INTERMEDIATE_ENCLAVE_FILE,
        PERMITTED_FILE,
    ] {
        match fs::remove_file(dir.join(file)) {
            Err(err) if err.kind() != io::ErrorKind::NotFound => return Err((file, err)),
            _ => {}
        }
    }
    Ok(())
}

/// The key that signs leaves. The enclave is preferred; a file is what is
/// left where there is none: Linux, an Intel Mac without a T2 chip, or a
/// session the enclave will not answer (ADR 0043).
enum CaKey {
    Enclave(jiyu_platform::enclave::Key),
    File(Box<KeyPair>),
}

impl CaKey {
    fn generate() -> Result<Self, CaError> {
        match jiyu_platform::enclave::generate() {
            Ok(key) => return Ok(Self::Enclave(key)),
            Err(err) => tracing::warn!(%err, "the CA's key is kept in a file instead of the Secure Enclave"),
        }
        Ok(Self::File(Box::new(KeyPair::generate_for(
            &PKCS_ECDSA_P256_SHA256,
        )?)))
    }

    fn load(dir: &Path, spki: &[u8]) -> Result<Self, CaError> {
        let invalid = |reason: String| CaError::Invalid {
            dir: dir.to_owned(),
            reason,
        };
        let not_its_key = |file: &str| invalid(format!("{file} is not the key of {INTERMEDIATE_FILE}"));
        let enclave = dir.join(INTERMEDIATE_ENCLAVE_FILE);
        let key_file = dir.join(INTERMEDIATE_KEY_FILE);
        if enclave.is_file() {
            let loaded = fs::read(&enclave)
                .map_err(at(&enclave))
                .and_then(|blob| jiyu_platform::enclave::load(&blob).map_err(|e| invalid(e.to_string())));
            let refused = match loaded.map(Self::Enclave) {
                Ok(key) if key.subject_public_key_info() == spki => return Ok(key),
                Ok(_) => not_its_key(INTERMEDIATE_ENCLAVE_FILE),
                Err(err) => err,
            };
            if !key_file.is_file() {
                return Err(refused);
            }
        }
        let pem = fs::read_to_string(&key_file).map_err(at(&key_file))?;
        let key = Self::File(Box::new(
            KeyPair::from_pem(&pem).map_err(|e| invalid(e.to_string()))?,
        ));
        if key.subject_public_key_info() != spki {
            return Err(not_its_key(INTERMEDIATE_KEY_FILE));
        }
        Ok(key)
    }
}

impl rcgen::PublicKeyData for CaKey {
    fn der_bytes(&self) -> &[u8] {
        match self {
            Self::Enclave(key) => key.public_key(),
            Self::File(key) => key.der_bytes(),
        }
    }

    fn algorithm(&self) -> &'static rcgen::SignatureAlgorithm {
        &PKCS_ECDSA_P256_SHA256
    }
}

impl rcgen::SigningKey for CaKey {
    fn sign(&self, message: &[u8]) -> Result<Vec<u8>, rcgen::Error> {
        match self {
            Self::Enclave(key) => key.sign(message).map_err(|err| {
                tracing::error!(
                    %err,
                    "the Secure Enclave did not sign with the CA's key, so no certificate is issued; `jiyu trust --renew` makes a new CA"
                );
                rcgen::Error::RemoteKeyError
            }),
            Self::File(key) => key.sign(message),
        }
    }
}

pub struct Authority {
    issuer: Issuer<'static, CaKey>,
    intermediate: CertificateDer<'static>,
    root: CertificateDer<'static>,
    /// The intermediate's `SubjectPublicKeyInfo`, which every chain this
    /// authority issues carries.
    spki: Vec<u8>,
}

impl Authority {
    pub fn load(dir: &Path) -> Result<Self, CaError> {
        if !exists(dir) {
            return Err(CaError::Missing(dir.to_owned()));
        }
        let invalid = |reason: String| CaError::Invalid {
            dir: dir.to_owned(),
            reason,
        };
        let _shared = File::open(dir.join(LOCK_FILE))
            .ok()
            .filter(|lock| lock.lock_shared().is_ok());
        let read_pem = |name: &str| {
            let path = dir.join(name);
            let pem = fs::read(&path).map_err(at(&path))?;
            CertificateDer::from_pem_slice(&pem).map_err(|e| invalid(format!("{name}: {e}")))
        };
        let intermediate = read_pem(INTERMEDIATE_FILE)?;
        let root = read_pem(ROOT_FILE)?;
        let issued = Parts::of(intermediate.as_ref())
            .ok_or_else(|| invalid(format!("{INTERMEDIATE_FILE} is not a certificate")))?;
        let key = CaKey::load(dir, issued.spki)?;
        let spki = key.subject_public_key_info();
        belong_together(&issued, &root, permitted(dir).as_deref()).map_err(invalid)?;

        // The issuer is rebuilt from the intermediate's fixed name and its key;
        // the authority key identifier is derived from the key, so it matches
        // the stored certificate.
        let no_constraints = NameConstraints {
            permitted_subtrees: Vec::new(),
            excluded_subtrees: Vec::new(),
        };
        let params = ca_params(INTERMEDIATE_NAME, 0, no_constraints, OffsetDateTime::now_utc());
        Ok(Self {
            issuer: Issuer::new(params, key),
            intermediate,
            root,
            spki,
        })
    }

    /// The base64 SHA-256 of the intermediate's public key, the form
    /// Chromium's `--ignore-certificate-errors-spki-list` takes.
    pub fn pin(&self) -> String {
        use base64::Engine as _;
        let digest = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, &self.spki);
        base64::engine::general_purpose::STANDARD.encode(digest.as_ref())
    }

    pub fn root(&self) -> &CertificateDer<'static> {
        &self.root
    }

    /// It says which CA this authority belongs to: two authorities loaded
    /// from the same files hold the same bytes here, and a CA made again by
    /// `jiyu trust --renew` holds different ones. That is how a daemon
    /// already signing with a CA tells it from the CA now on disk, without
    /// trusting the files' timestamps.
    pub fn intermediate(&self) -> &CertificateDer<'static> {
        &self.intermediate
    }

    pub fn issue(&self, host: &str) -> Result<Leaf, CaError> {
        let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)?;
        let mut params = CertificateParams::new(vec![host.to_owned()])?;
        let mut name = DistinguishedName::new();
        // The CN is limited to 64 characters; clients match the SAN anyway.
        name.push(DnType::CommonName, host.chars().take(64).collect::<String>());
        params.distinguished_name = name;
        params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        let now = OffsetDateTime::now_utc();
        params.not_before = now - Duration::hours(1);
        params.not_after = now + LEAF_LIFETIME;

        let leaf = params.signed_by(&key, &self.issuer)?;
        let key_der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der()));
        let signing_key =
            rustls::crypto::aws_lc_rs::sign::any_ecdsa_type(&key_der).map_err(|e| CaError::Invalid {
                dir: PathBuf::new(),
                reason: e.to_string(),
            })?;
        let chain = vec![leaf.der().clone(), self.intermediate.clone()];
        Ok(Leaf {
            key: Arc::new(CertifiedKey::new(chain, signing_key)),
            not_before: params.not_before,
            not_after: params.not_after,
        })
    }
}

/// The expiry travels with the certificate because that is the only clock
/// that decides whether a browser accepts it.
pub struct Leaf {
    pub key: Arc<CertifiedKey>,
    pub not_before: OffsetDateTime,
    pub not_after: OffsetDateTime,
}

impl Leaf {
    /// Whether it can still be handed out rather than issued again.
    pub fn still_good(&self) -> bool {
        crate::resolver::still_good(self.not_before, self.not_after, OffsetDateTime::now_utc())
    }
}

fn ca_params(
    common_name: &str,
    path_len: u8,
    constraints: NameConstraints,
    now: OffsetDateTime,
) -> CertificateParams {
    let mut params = CertificateParams::default();
    let mut name = DistinguishedName::new();
    name.push(DnType::CommonName, common_name);
    name.push(DnType::OrganizationName, "jiyu");
    params.distinguished_name = name;
    params.is_ca = IsCa::Ca(BasicConstraints::Constrained(path_len));
    params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    if !constraints.permitted_subtrees.is_empty() {
        params.name_constraints = Some(constraints);
    }
    params.not_before = now - Duration::hours(1);
    params.not_after = now + CA_LIFETIME;
    params
}

/// `local` was permitted here so that turning on sharing over the local
/// network (ADR 0012) would not need a new CA. That paid for one step with
/// the whole Bonjour namespace: every NAS, printer, and colleague's machine
/// on whatever network the user joins. Whoever can sign with the
/// intermediate key, which is any process of this user while it runs here,
/// even with the key in the Secure Enclave (ADR 0043), could then be a
/// silent man in the middle for all of them (ADR 0015). The shared names have a CA of
/// their own instead ([`generate_network`]), which this machine never trusts.
fn name_constraints(tlds: &[&str]) -> NameConstraints {
    let mut permitted: Vec<GeneralSubtree> = tlds
        .iter()
        .map(|name| GeneralSubtree::DnsName((*name).to_owned()))
        .collect();
    permitted.push(GeneralSubtree::IpAddress(CidrSubnet::from_v4_prefix(
        Ipv4Addr::LOCALHOST.octets(),
        32,
    )));
    permitted.push(GeneralSubtree::IpAddress(CidrSubnet::from_v6_prefix(
        Ipv6Addr::LOCALHOST.octets(),
        128,
    )));
    NameConstraints {
        permitted_subtrees: permitted,
        excluded_subtrees: Vec::new(),
    }
}

fn belong_together(
    intermediate: &Parts<'_>,
    root: &CertificateDer<'_>,
    permitted: Option<&str>,
) -> Result<(), String> {
    let signer = Parts::of(root.as_ref())
        .and_then(|root| root.public_key())
        .ok_or_else(|| format!("{ROOT_FILE} is not a certificate"))?;
    aws_lc_rs::signature::UnparsedPublicKey::new(&aws_lc_rs::signature::ECDSA_P256_SHA256_ASN1, signer)
        .verify(intermediate.tbs, intermediate.signature)
        .map_err(|_| format!("{ROOT_FILE} did not sign {INTERMEDIATE_FILE}"))?;
    let Some(permitted) = permitted else {
        return Ok(());
    };
    let held = webpki::anchor_from_trusted_cert(root).map_err(|e| format!("{ROOT_FILE}: {e}"))?;
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).map_err(|e| e.to_string())?;
    let recorded = ca_params(
        ROOT_NAME,
        1,
        constraints_for(permitted),
        OffsetDateTime::now_utc(),
    )
    .self_signed(&key)
    .map_err(|e| e.to_string())?;
    let recorded = recorded.der();
    let wanted = webpki::anchor_from_trusted_cert(recorded).map_err(|e| e.to_string())?;
    if held.name_constraints.as_deref() != wanted.name_constraints.as_deref() {
        return Err(format!(
            "the names {ROOT_FILE} may vouch for are not the ones {PERMITTED_FILE} records"
        ));
    }
    Ok(())
}

fn constraints_for(permitted: &str) -> NameConstraints {
    let mut subtrees = Vec::new();
    let mut addresses = false;
    for line in permitted.lines() {
        if let Some(name) = line.strip_prefix("dns:") {
            subtrees.push(GeneralSubtree::DnsName(name.to_owned()));
        } else if let Some((address, prefix)) = line.strip_prefix("ip:").and_then(|cidr| cidr.split_once('/'))
            && let Ok(prefix) = prefix.parse()
        {
            addresses = true;
            match address.parse() {
                Ok(IpAddr::V4(v4)) => subtrees.push(GeneralSubtree::IpAddress(CidrSubnet::from_v4_prefix(
                    v4.octets(),
                    prefix,
                ))),
                Ok(IpAddr::V6(v6)) => subtrees.push(GeneralSubtree::IpAddress(CidrSubnet::from_v6_prefix(
                    v6.octets(),
                    prefix,
                ))),
                Err(_) => {}
            }
        }
    }
    let excluded_subtrees = if subtrees.is_empty() || addresses {
        Vec::new()
    } else {
        vec![
            GeneralSubtree::IpAddress(CidrSubnet::from_v4_prefix([0; 4], 0)),
            GeneralSubtree::IpAddress(CidrSubnet::from_v6_prefix([0; 16], 0)),
        ]
    };
    NameConstraints {
        permitted_subtrees: subtrees,
        excluded_subtrees,
    }
}

struct Parts<'a> {
    tbs: &'a [u8],
    spki: &'a [u8],
    signature: &'a [u8],
}

impl<'a> Parts<'a> {
    fn of(der: &'a [u8]) -> Option<Self> {
        let tbs = Der::read(Der::read(der)?.content)?;
        let signature = bit_string(Der::read(tbs.rest)?.rest)?;
        let mut fields = tbs.content;
        let mut spki = None;
        for _ in 0..7 {
            let field = Der::read(fields)?;
            spki = Some(field.whole);
            fields = field.rest;
        }
        Some(Self {
            tbs: tbs.whole,
            spki: spki?,
            signature,
        })
    }

    fn public_key(&self) -> Option<&'a [u8]> {
        bit_string(Der::read(Der::read(self.spki)?.content)?.rest)
    }
}

fn bit_string(input: &[u8]) -> Option<&[u8]> {
    match Der::read(input)? {
        Der {
            tag: 0x03,
            content: [0, bits @ ..],
            ..
        } => Some(bits),
        _ => None,
    }
}

struct Der<'a> {
    tag: u8,
    whole: &'a [u8],
    content: &'a [u8],
    rest: &'a [u8],
}

impl<'a> Der<'a> {
    fn read(input: &'a [u8]) -> Option<Self> {
        let (&tag, rest) = input.split_first()?;
        let (&first, rest) = rest.split_first()?;
        let (length, rest) = if first < 0x80 {
            (usize::from(first), rest)
        } else {
            let count = usize::from(first & 0x7f);
            if count == 0 || count > 4 || rest.len() < count {
                return None;
            }
            let (bytes, rest) = rest.split_at(count);
            (
                bytes
                    .iter()
                    .fold(0, |length, &byte| length << 8 | usize::from(byte)),
                rest,
            )
        };
        if rest.len() < length {
            return None;
        }
        let header = input.len() - rest.len();
        let (content, rest) = rest.split_at(length);
        Some(Self {
            tag,
            whole: &input[..header + length],
            content,
            rest,
        })
    }
}

#[cfg(test)]
mod der;

fn at(path: &Path) -> impl FnOnce(io::Error) -> CaError {
    let path = path.to_owned();
    move |source| CaError::Io { path, source }
}

fn write(path: &Path, bytes: &[u8]) -> Result<(), CaError> {
    jiyu_platform::private::write(path, bytes).map_err(at(path))
}

#[cfg(test)]
mod tests {
    use rustls::RootCertStore;
    use rustls::client::WebPkiServerVerifier;
    use rustls::client::danger::ServerCertVerifier;
    use rustls::pki_types::{ServerName, UnixTime};

    use super::*;

    /// Whether the intermediate's key in `dir` is held by the Secure Enclave.
    fn key_in_enclave(dir: &Path) -> bool {
        dir.join(INTERMEDIATE_ENCLAVE_FILE).is_file()
    }

    fn authority(dir: &tempfile::TempDir) -> Authority {
        generate(dir.path(), &["localhost"]).unwrap();
        Authority::load(dir.path()).unwrap()
    }

    fn verify(authority: &Authority, cert: &CertifiedKey, name: &str) -> Result<(), rustls::Error> {
        let mut roots = RootCertStore::empty();
        roots.add(authority.root().clone()).unwrap();
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let verifier = WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider)
            .build()
            .unwrap();
        verifier
            .verify_server_cert(
                &cert.cert[0],
                &cert.cert[1..],
                &ServerName::try_from(name.to_owned()).unwrap(),
                &[],
                UnixTime::now(),
            )
            .map(|_| ())
    }

    #[test]
    fn issued_leaves_verify_against_the_root() {
        let dir = tempfile::tempdir().unwrap();
        let ca = authority(&dir);
        for host in ["main.shop.localhost", "api.fix-cart.shop.localhost"] {
            let leaf = ca.issue(host).unwrap().key;
            verify(&ca, &leaf, host).unwrap();
        }
    }

    #[test]
    fn a_leaf_is_valid_for_its_exact_name_only() {
        let dir = tempfile::tempdir().unwrap();
        let ca = authority(&dir);
        let leaf = ca.issue("main.shop.localhost").unwrap().key;
        assert!(verify(&ca, &leaf, "other.shop.localhost").is_err());
    }

    #[test]
    fn names_outside_the_constraints_fail_even_if_signed() {
        let dir = tempfile::tempdir().unwrap();
        let ca = authority(&dir);
        let leaf = ca.issue("example.com").unwrap().key;
        let err = verify(&ca, &leaf, "example.com").unwrap_err();
        assert!(format!("{err:?}").contains("NameConstraint"), "{err:?}");
    }

    #[test]
    fn nothing_outside_jiyus_own_names_can_be_vouched_for() {
        let dir = tempfile::tempdir().unwrap();
        let ca = authority(&dir);
        for name in ["main-shop.local", "printer.local", "shop.test"] {
            let leaf = ca.issue(name).unwrap().key;
            assert!(
                verify(&ca, &leaf, name).is_err(),
                "a leaf for {name} must not verify"
            );
        }
    }

    #[test]
    fn names_and_addresses_outside_the_tld_and_loopback_fail() {
        let dir = tempfile::tempdir().unwrap();
        let ca = authority(&dir);
        for name in [
            "localhost.example.com",
            "notlocalhost",
            "192.168.1.10",
            "10.0.0.1",
            "127.0.0.2",
            "fe80::1",
        ] {
            let leaf = ca.issue(name).unwrap().key;
            assert!(
                verify(&ca, &leaf, name).is_err(),
                "a leaf for {name} must not verify"
            );
        }
        for name in ["127.0.0.1", "::1", "main.shop.localhost"] {
            let leaf = ca.issue(name).unwrap().key;
            verify(&ca, &leaf, name).unwrap();
        }
    }

    fn parsed(der: &[u8]) -> x509_parser::certificate::X509Certificate<'_> {
        x509_parser::parse_x509_certificate(der).unwrap().1
    }

    fn lifetime(cert: &x509_parser::certificate::X509Certificate<'_>) -> Duration {
        let validity = cert.validity();
        Duration::seconds(validity.not_after.timestamp() - validity.not_before.timestamp())
    }

    fn eku(cert: &x509_parser::certificate::X509Certificate<'_>) -> Option<Vec<&'static str>> {
        let eku = cert.extended_key_usage().unwrap()?.value;
        let named = [
            (eku.any, "any"),
            (eku.server_auth, "serverAuth"),
            (eku.client_auth, "clientAuth"),
            (eku.code_signing, "codeSigning"),
            (eku.email_protection, "emailProtection"),
            (eku.time_stamping, "timeStamping"),
            (eku.ocsp_signing, "ocspSigning"),
        ];
        assert!(eku.other.is_empty(), "{:?}", eku.other);
        Some(
            named
                .into_iter()
                .filter(|(set, _)| *set)
                .map(|(_, name)| name)
                .collect(),
        )
    }

    fn constraints(cert: &x509_parser::certificate::X509Certificate<'_>) -> Vec<String> {
        let constraints = cert.name_constraints().unwrap().unwrap();
        assert!(constraints.critical);
        assert!(constraints.value.excluded_subtrees.is_none());
        constraints
            .value
            .permitted_subtrees
            .as_ref()
            .unwrap()
            .iter()
            .map(|subtree| match subtree.base {
                x509_parser::extensions::GeneralName::DNSName(name) => format!("dns:{name}"),
                x509_parser::extensions::GeneralName::IPAddress(bytes) => format!("ip:{bytes:02x?}"),
                ref other => panic!("an unexpected constraint: {other:?}"),
            })
            .collect()
    }

    #[test]
    fn a_leaf_lives_seven_days_and_serves_tls_servers_only() {
        let dir = tempfile::tempdir().unwrap();
        let ca = authority(&dir);
        let leaf = ca.issue("main.shop.localhost").unwrap().key;
        let cert = parsed(&leaf.cert[0]);

        assert_eq!(LEAF_LIFETIME, Duration::days(7));
        assert_eq!(lifetime(&cert), LEAF_LIFETIME + Duration::hours(1));
        assert_eq!(eku(&cert), Some(vec!["serverAuth"]));
        let usage = cert.key_usage().unwrap().unwrap();
        assert!(usage.critical);
        assert!(usage.value.digital_signature());
        assert_eq!(usage.value.flags.count_ones(), 1);
        assert!(!cert.is_ca());
        assert_eq!(leaf.cert.len(), 2, "the leaf travels with the intermediate");
    }

    #[test]
    fn the_intermediate_signs_tls_server_leaves_under_the_tld_only() {
        let dir = tempfile::tempdir().unwrap();
        generate(dir.path(), &["localhost"]).unwrap();
        let intermediate = CertificateDer::from_pem_file(dir.path().join(INTERMEDIATE_FILE)).unwrap();
        let root = CertificateDer::from_pem_file(dir.path().join(ROOT_FILE)).unwrap();
        let expected = [
            "dns:localhost".to_owned(),
            "ip:[7f, 00, 00, 01, ff, ff, ff, ff]".to_owned(),
            format!(
                "ip:{:02x?}",
                [&Ipv6Addr::LOCALHOST.octets()[..], &[0xff; 16]].concat()
            ),
        ];

        for (der, path_len, extended) in [(&intermediate, 0, Some(vec!["serverAuth"])), (&root, 1, None)] {
            let cert = parsed(der);
            assert_eq!(CA_LIFETIME, Duration::days(3650));
            assert_eq!(lifetime(&cert), CA_LIFETIME + Duration::hours(1));
            assert_eq!(eku(&cert), extended);
            let basic = cert.basic_constraints().unwrap().unwrap();
            assert!(basic.critical);
            assert!(basic.value.ca);
            assert_eq!(basic.value.path_len_constraint, Some(path_len));
            let usage = cert.key_usage().unwrap().unwrap().value;
            assert!(usage.key_cert_sign() && usage.crl_sign());
            assert_eq!(usage.flags.count_ones(), 2);
            assert_eq!(constraints(&cert), expected);
        }
    }

    #[test]
    fn the_network_ca_vouches_for_local_names_and_nothing_else() {
        let dir = tempfile::tempdir().unwrap();
        generate_network(dir.path()).unwrap();
        let ca = Authority::load(dir.path()).unwrap();
        let leaf = ca.issue("main-shop.local").unwrap().key;
        verify(&ca, &leaf, "main-shop.local").unwrap();
        for name in ["main.shop.localhost", "example.com", "127.0.0.1"] {
            let leaf = ca.issue(name).unwrap().key;
            assert!(
                verify(&ca, &leaf, name).is_err(),
                "a leaf for {name} must not verify"
            );
        }
        assert_eq!(permitted(dir.path()).as_deref(), Some("dns:local\n"));
    }

    #[test]
    fn the_browser_ca_vouches_for_api_domains_and_is_pinned_by_its_key() {
        use base64::Engine as _;

        let dir = tempfile::tempdir().unwrap();
        generate_browser(dir.path()).unwrap();
        let ca = Authority::load(dir.path()).unwrap();
        for name in ["api.example.com", "auth.dev.example.org"] {
            let leaf = ca.issue(name).unwrap().key;
            verify(&ca, &leaf, name).unwrap();
        }

        let digest = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, &ca.spki);
        assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(ca.pin())
                .unwrap(),
            digest.as_ref()
        );
        assert_eq!(Authority::load(dir.path()).unwrap().pin(), ca.pin());

        let other = tempfile::tempdir().unwrap();
        generate_browser(other.path()).unwrap();
        assert_ne!(Authority::load(other.path()).unwrap().pin(), ca.pin());
    }

    #[test]
    fn what_the_ca_may_vouch_for_is_read_from_its_root() {
        let dir = tempfile::tempdir().unwrap();
        generate(dir.path(), &["localhost"]).unwrap();
        assert!(permits_only(dir.path(), &["localhost"]));
        assert!(!permits_only(dir.path(), &["test"]));
        assert_eq!(permitted_tlds(dir.path()), Some(vec!["localhost".to_owned()]));

        std::fs::remove_file(dir.path().join(PERMITTED_FILE)).unwrap();
        assert!(permits_only(dir.path(), &["localhost"]));
        assert_eq!(permitted_tlds(dir.path()), Some(vec!["localhost".to_owned()]));

        std::fs::remove_file(dir.path().join(ROOT_FILE)).unwrap();
        assert!(!permits_only(dir.path(), &["localhost"]));
        assert_eq!(permitted_tlds(dir.path()), None);
    }

    #[test]
    fn the_scope_the_prompts_name_is_the_scope_the_ca_was_issued_with() {
        for tlds in [&["localhost"][..], &["localhost", "test"][..]] {
            let dir = tempfile::tempdir().unwrap();
            generate(dir.path(), tlds).unwrap();
            let ca = Authority::load(dir.path()).unwrap();

            let scope = permitted_scope(tlds);
            let claimed: Vec<&str> = scope
                .split_whitespace()
                .map(|word| word.trim_end_matches(','))
                .filter(|word| word.starts_with('.'))
                .collect();
            let written: Vec<String> = permitted_list(tlds)
                .lines()
                .filter_map(|line| line.strip_prefix("dns:"))
                .map(|name| format!(".{name}"))
                .collect();
            assert_eq!(claimed, written, "the prompt and the CA name different scopes");

            for name in &claimed {
                let host = format!("main.shop{name}");
                let leaf = ca.issue(&host).unwrap().key;
                verify(&ca, &leaf, &host).unwrap_or_else(|err| {
                    panic!("the prompt promises {name}, but a leaf under it fails: {err:?}")
                });
            }
            for line in permitted_list(tlds).lines() {
                if let Some(ip) = line.strip_prefix("ip:") {
                    let addr = ip.split('/').next().unwrap();
                    assert!(
                        addr.parse::<std::net::IpAddr>().unwrap().is_loopback(),
                        "the prompt calls {addr} a loopback address"
                    );
                }
            }
        }
    }

    #[test]
    fn only_the_intermediate_key_is_written_and_every_file_is_private() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        generate(dir.path(), &["localhost"]).unwrap();
        let mut files: Vec<String> = fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        files.sort();
        let key_file = if key_in_enclave(dir.path()) {
            INTERMEDIATE_ENCLAVE_FILE
        } else {
            INTERMEDIATE_KEY_FILE
        };
        let mut expected = [key_file, INTERMEDIATE_FILE, LOCK_FILE, PERMITTED_FILE, ROOT_FILE];
        expected.sort_unstable();
        assert_eq!(files, expected);

        let mode = |name: &str| fs::metadata(dir.path().join(name)).unwrap().permissions().mode() & 0o777;
        for file in expected {
            assert_eq!(mode(file), 0o600, "{file}");
        }
        assert_eq!(
            fs::metadata(dir.path()).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }

    #[test]
    fn the_key_goes_to_the_enclave_where_there_is_one() {
        let dir = tempfile::tempdir().unwrap();
        generate(dir.path(), &["localhost"]).unwrap();
        let has_enclave = jiyu_platform::enclave::generate().is_ok();
        assert_eq!(key_in_enclave(dir.path()), has_enclave);
        assert_eq!(dir.path().join(INTERMEDIATE_KEY_FILE).exists(), !has_enclave);
    }

    #[test]
    fn a_ca_whose_key_is_in_a_file_still_loads() {
        let dir = tempfile::tempdir().unwrap();
        let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
        let root = ca_params(
            ROOT_NAME,
            1,
            name_constraints(&["localhost"]),
            OffsetDateTime::now_utc(),
        )
        .self_signed(&key)
        .unwrap();
        // A CA whose root and intermediate share a key is enough to load.
        write(
            &dir.path().join(INTERMEDIATE_KEY_FILE),
            key.serialize_pem().as_bytes(),
        )
        .unwrap();
        write(&dir.path().join(INTERMEDIATE_FILE), root.pem().as_bytes()).unwrap();
        write(&dir.path().join(ROOT_FILE), root.pem().as_bytes()).unwrap();
        assert!(!key_in_enclave(dir.path()));
        let ca = Authority::load(dir.path()).unwrap();
        assert_eq!(ca.spki, key.subject_public_key_info());
        ca.issue("main.shop.localhost").unwrap();
    }

    #[test]
    fn loading_without_a_ca_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let Err(err) = Authority::load(dir.path()) else {
            panic!("an empty directory loaded as a CA");
        };
        assert!(matches!(err, CaError::Missing(_)), "{err}");
        assert!(err.to_string().contains("`jiyu init`"), "{err}");
    }

    #[test]
    fn a_file_that_cannot_be_read_is_named() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(ROOT_FILE), "").unwrap();
        let Err(err) = Authority::load(dir.path()) else {
            panic!("a CA without its key loaded");
        };
        let said = err.to_string();
        assert!(said.contains(INTERMEDIATE_FILE), "{said}");
    }

    #[test]
    fn the_root_is_named_where_it_is_written() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!exists(dir.path()));
        assert_eq!(root_path(dir.path()), dir.path().join(ROOT_FILE));

        generate(dir.path(), &["localhost"]).unwrap();
        assert!(exists(dir.path()));
        assert!(root_path(dir.path()).is_file());
    }

    fn file_key_ca(tlds: &[&str]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        assert!(generate_with_the_key_in_a_file(dir.path(), tlds).unwrap());
        dir
    }

    fn refused(dir: &Path) -> String {
        match Authority::load(dir) {
            Err(err @ CaError::Invalid { .. }) => err.to_string(),
            Err(err) => panic!("refused for another reason: {err}"),
            Ok(_) => panic!("a CA whose files do not belong together loaded"),
        }
    }

    #[test]
    fn makers_racing_on_one_directory_end_with_one_ca_whose_leaves_verify() {
        let parent = tempfile::tempdir().unwrap();
        let dir = parent.path().join("ca");
        let made: Vec<bool> = std::thread::scope(|scope| {
            let makers: Vec<_> = (0..8)
                .map(|_| scope.spawn(|| generate_with_the_key_in_a_file(&dir, &["localhost"]).unwrap()))
                .collect();
            makers.into_iter().map(|maker| maker.join().unwrap()).collect()
        });
        assert_eq!(made.iter().filter(|made| **made).count(), 1, "{made:?}");

        let ca = Authority::load(&dir).unwrap();
        let leaf = ca.issue("main.shop.localhost").unwrap().key;
        verify(&ca, &leaf, "main.shop.localhost").unwrap();
    }

    #[test]
    fn a_maker_that_finds_a_ca_keeps_it() {
        let dir = file_key_ca(&["localhost"]);
        let before = fs::read(dir.path().join(INTERMEDIATE_FILE)).unwrap();
        assert!(!generate_with_the_key_in_a_file(dir.path(), &["localhost"]).unwrap());
        assert_eq!(fs::read(dir.path().join(INTERMEDIATE_FILE)).unwrap(), before);
    }

    #[test]
    fn a_key_from_another_ca_is_refused() {
        let a = file_key_ca(&["localhost"]);
        let b = file_key_ca(&["localhost"]);
        fs::copy(
            a.path().join(INTERMEDIATE_KEY_FILE),
            b.path().join(INTERMEDIATE_KEY_FILE),
        )
        .unwrap();
        let said = refused(b.path());
        assert!(said.contains(INTERMEDIATE_KEY_FILE), "{said}");
    }

    #[test]
    fn an_intermediate_and_its_key_under_another_root_are_refused() {
        let a = file_key_ca(&["localhost"]);
        let b = file_key_ca(&["localhost"]);
        fs::copy(a.path().join(ROOT_FILE), b.path().join(ROOT_FILE)).unwrap();
        let said = refused(b.path());
        assert!(said.contains("did not sign"), "{said}");
    }

    #[test]
    fn a_root_that_vouches_for_other_names_than_recorded_is_refused() {
        let dir = file_key_ca(&["localhost"]);
        fs::write(dir.path().join(PERMITTED_FILE), permitted_list(&["test"])).unwrap();
        let said = refused(dir.path());
        assert!(said.contains(PERMITTED_FILE), "{said}");

        fs::remove_file(dir.path().join(PERMITTED_FILE)).unwrap();
        Authority::load(dir.path()).unwrap();
    }

    #[test]
    fn every_kind_of_ca_matches_what_it_records() {
        for make in [generate_network, generate_browser] {
            let dir = tempfile::tempdir().unwrap();
            assert!(make(dir.path()).unwrap());
            Authority::load(dir.path()).unwrap();
        }
    }

    #[test]
    fn a_stale_enclave_key_beside_a_fresh_file_key_is_never_used() {
        let dir = file_key_ca(&["localhost"]);
        fs::write(dir.path().join(INTERMEDIATE_ENCLAVE_FILE), b"stale").unwrap();
        let ca = Authority::load(dir.path()).unwrap();
        let key =
            KeyPair::from_pem(&fs::read_to_string(dir.path().join(INTERMEDIATE_KEY_FILE)).unwrap()).unwrap();
        assert_eq!(ca.spki, key.subject_public_key_info());
        let leaf = ca.issue("main.shop.localhost").unwrap().key;
        verify(&ca, &leaf, "main.shop.localhost").unwrap();
    }

    #[test]
    fn making_a_ca_takes_away_the_key_of_the_other_kind() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(INTERMEDIATE_ENCLAVE_FILE), b"stale").unwrap();
        generate_with_the_key_in_a_file(dir.path(), &["localhost"]).unwrap();
        assert!(!dir.path().join(INTERMEDIATE_ENCLAVE_FILE).exists());
    }

    #[test]
    fn renewing_replaces_the_ca_as_a_whole() {
        let dir = file_key_ca(&["localhost"]);
        let before = Authority::load(dir.path()).unwrap();
        renew(dir.path(), &["test"]).unwrap();
        let after = Authority::load(dir.path()).unwrap();
        assert_ne!(before.intermediate(), after.intermediate());
        assert_ne!(before.root(), after.root());
        assert!(permits_only(dir.path(), &["test"]));
        let leaf = after.issue("main.shop.test").unwrap().key;
        verify(&after, &leaf, "main.shop.test").unwrap();
    }

    #[test]
    fn a_fresh_leaf_is_still_good_and_one_at_its_expiry_is_not() {
        let dir = tempfile::tempdir().unwrap();
        let mut leaf = authority(&dir).issue("main.shop.localhost").unwrap();
        assert!(leaf.still_good());
        leaf.not_after = OffsetDateTime::now_utc();
        assert!(!leaf.still_good());
    }

    #[test]
    fn a_leaf_from_a_clock_that_was_ahead_is_not_still_good() {
        let dir = tempfile::tempdir().unwrap();
        let mut leaf = authority(&dir).issue("main.shop.localhost").unwrap();
        assert!(leaf.not_before < OffsetDateTime::now_utc());
        leaf.not_before = OffsetDateTime::now_utc() + Duration::hours(2);
        assert!(!leaf.still_good());
    }

    #[test]
    fn a_scope_of_no_names_is_the_loopback_addresses_alone() {
        assert_eq!(permitted_scope(&[]), "the loopback addresses");
        assert_eq!(
            permitted_scope(&["localhost"]),
            "names under .localhost and for the loopback addresses"
        );
        assert_eq!(
            permitted_scope(&["localhost", "test", "dev"]),
            "names under .localhost, .test and .dev and for the loopback addresses"
        );
    }

    #[test]
    fn removing_the_ca_takes_every_file_and_can_be_run_again() {
        let dir = tempfile::tempdir().unwrap();
        generate(dir.path(), &["localhost"]).unwrap();

        remove(dir.path()).unwrap();
        assert!(!exists(dir.path()));
        let left: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(left, [LOCK_FILE]);

        remove(dir.path()).unwrap();
    }

    #[test]
    fn a_file_that_cannot_be_removed_is_named() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join(INTERMEDIATE_FILE)).unwrap();
        fs::write(dir.path().join(INTERMEDIATE_FILE).join("x"), "").unwrap();

        let (file, err) = remove(dir.path()).unwrap_err();
        assert_eq!(file, INTERMEDIATE_FILE);
        assert_ne!(err.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn a_damaged_key_makes_the_ca_unusable_rather_than_missing() {
        let dir = file_key_ca(&["localhost"]);
        fs::write(dir.path().join(INTERMEDIATE_KEY_FILE), "not a key").unwrap();

        let err = Authority::load(dir.path()).err().unwrap();
        assert!(
            matches!(&err, CaError::Invalid { dir: d, .. } if d == dir.path()),
            "{err}"
        );
        assert!(err.to_string().starts_with("the CA files in "), "{err}");
    }

    #[test]
    fn a_damaged_enclave_key_makes_the_ca_unusable() {
        let dir = file_key_ca(&["localhost"]);
        fs::remove_file(dir.path().join(INTERMEDIATE_KEY_FILE)).unwrap();
        fs::write(dir.path().join(INTERMEDIATE_ENCLAVE_FILE), "not a wrapped key").unwrap();

        assert!(matches!(
            Authority::load(dir.path()),
            Err(CaError::Invalid { .. })
        ));
    }

    #[test]
    fn a_ca_with_its_key_file_gone_says_what_could_not_be_read() {
        let dir = file_key_ca(&["localhost"]);
        fs::remove_file(dir.path().join(INTERMEDIATE_KEY_FILE)).unwrap();

        let err = Authority::load(dir.path()).err().unwrap();
        assert!(
            matches!(&err, CaError::Io { path, .. } if *path == dir.path().join(INTERMEDIATE_KEY_FILE)),
            "{err}"
        );
    }

    #[test]
    fn a_damaged_certificate_beside_a_good_key_makes_the_ca_unusable() {
        let dir = tempfile::tempdir().unwrap();
        let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
        write(
            &dir.path().join(INTERMEDIATE_KEY_FILE),
            key.serialize_pem().as_bytes(),
        )
        .unwrap();
        fs::write(dir.path().join(INTERMEDIATE_FILE), "not a certificate").unwrap();
        fs::write(dir.path().join(ROOT_FILE), "not a certificate").unwrap();

        assert!(matches!(
            Authority::load(dir.path()),
            Err(CaError::Invalid { .. })
        ));
    }

    #[test]
    fn a_leaf_just_issued_is_still_good() {
        let dir = tempfile::tempdir().unwrap();
        let leaf = authority(&dir).issue("main.shop.localhost").unwrap();
        assert!(leaf.still_good());
    }
}
