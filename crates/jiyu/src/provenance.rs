use anyhow::{Context, bail};
use sigstore_verify::crypto::FulcioCiClaims;
use sigstore_verify::trust_root::{SIGSTORE_PRODUCTION_TRUSTED_ROOT, TrustedRoot};
use sigstore_verify::types::intoto::Statement;
use sigstore_verify::types::{Bundle, Sha256Hash, SignatureContent};
use sigstore_verify::{Error, IdentityMatcher, SubjectAltName, VerificationPolicy};

pub const ARCHIVE: &str = "jiyu-aarch64-apple-darwin.tar.gz";
pub const BUNDLE: &str = "jiyu-aarch64-apple-darwin.tar.gz.sigstore.json";
pub const ISSUER: &str = "https://token.actions.githubusercontent.com";
pub const REPOSITORY_ID: &str = "1340210621";
pub const OWNER_ID: &str = "102337893";
pub const PREDICATE_TYPE: &str = "https://slsa.dev/provenance/v1";
const PAYLOAD_TYPE: &str = "application/vnd.in-toto+json";

pub fn signer(tag: &str) -> String {
    format!("https://github.com/naitokosuke/jiyu/.github/workflows/release.yml@refs/tags/{tag}")
}

pub fn verify(tag: &str, archive: &[u8], bundle: &[u8]) -> anyhow::Result<()> {
    verify_digest(tag, &jiyu_pki::outbound::sha256_hex(archive), bundle)
}

fn verify_digest(tag: &str, digest: &str, bundle: &[u8]) -> anyhow::Result<()> {
    let hash = Sha256Hash::from_hex(digest).context("the archive digest is not SHA-256 hex")?;
    let bundle = std::str::from_utf8(bundle)
        .ok()
        .and_then(|json| Bundle::from_json(json).ok())
        .with_context(|| format!("{BUNDLE} of {tag} is not a Sigstore bundle; nothing was changed"))?;
    let root = TrustedRoot::from_json(SIGSTORE_PRODUCTION_TRUSTED_ROOT)
        .context("the Sigstore trusted root built into this jiyu does not parse")?;
    let policy = VerificationPolicy::new(IdentityMatcher::Uri(signer(tag)), ISSUER);
    let result = sigstore_verify::verify(hash, &bundle, &policy, &root).map_err(|err| refusal(tag, err))?;
    if !(result.certificate_verified()
        && result.sct_verified()
        && result.tlog_verified()
        && result.identity_policy_checked())
    {
        bail!("{tag} was not fully verified against its signature bundle; nothing was changed");
    }
    let certificate = result
        .certificate()
        .with_context(|| format!("{BUNDLE} of {tag} carries no signing certificate; nothing was changed"))?;
    let identity = match result.identity() {
        Some(SubjectAltName::Uri(uri)) => Some(uri.as_str()),
        _ => None,
    };
    check_claims(
        tag,
        identity,
        certificate.issuer.as_deref(),
        &certificate.ci_claims,
    )?;
    check_statement(tag, &statement(tag, &bundle)?, digest)
}

fn refusal(tag: &str, err: Error) -> anyhow::Error {
    let said = match &err {
        Error::ArtifactMismatch { .. } => {
            format!("{ARCHIVE} of {tag} is not the file the release workflow attested; nothing was changed")
        }
        Error::IdentityMismatch { actual, .. } => format!(
            "{tag} was signed by {}, not by naitokosuke/jiyu's release.yml at refs/tags/{tag}; nothing was changed",
            actual.as_ref().map_or("an unknown identity", |san| san.as_str())
        ),
        Error::IssuerMismatch { actual, .. } => format!(
            "{tag} was signed through {}, not {ISSUER}; nothing was changed",
            actual.as_deref().unwrap_or("an unknown issuer")
        ),
        _ => format!("the signature of {tag} did not verify; nothing was changed"),
    };
    anyhow::Error::new(err).context(said)
}

fn statement(tag: &str, bundle: &Bundle) -> anyhow::Result<Statement> {
    let SignatureContent::DsseEnvelope(envelope) = &bundle.content else {
        bail!("{BUNDLE} of {tag} holds no attestation; nothing was changed");
    };
    if envelope.payload_type != PAYLOAD_TYPE {
        bail!(
            "{BUNDLE} of {tag} holds {}, not an in-toto statement; nothing was changed",
            envelope.payload_type
        );
    }
    serde_json::from_slice(envelope.payload.as_bytes())
        .with_context(|| format!("the attestation in {BUNDLE} of {tag} does not parse; nothing was changed"))
}

pub fn check_claims(
    tag: &str,
    identity: Option<&str>,
    issuer: Option<&str>,
    claims: &FulcioCiClaims,
) -> anyhow::Result<()> {
    let signer = signer(tag);
    let source_ref = format!("refs/tags/{tag}");
    let expected = [
        ("the identity", identity, signer.as_str()),
        ("the OIDC issuer", issuer, ISSUER),
        (
            "the build signer",
            claims.build_signer_uri.as_deref(),
            signer.as_str(),
        ),
        (
            "the build config",
            claims.build_config_uri.as_deref(),
            signer.as_str(),
        ),
        (
            "the source ref",
            claims.source_repository_ref.as_deref(),
            source_ref.as_str(),
        ),
        (
            "the repository ID",
            claims.source_repository_identifier.as_deref(),
            REPOSITORY_ID,
        ),
        (
            "the owner ID",
            claims.source_repository_owner_identifier.as_deref(),
            OWNER_ID,
        ),
        ("the build trigger", claims.build_trigger.as_deref(), "push"),
    ];
    if claims.runner_environment.as_deref() != Some("github-hosted") {
        bail!(
            "{tag} was built on a {} runner, not a GitHub-hosted one; nothing was changed",
            claims.runner_environment.as_deref().unwrap_or("unnamed")
        );
    }
    for (what, actual, wanted) in expected {
        if actual != Some(wanted) {
            bail!(
                "{tag} was signed with {what} {}, not {wanted} as naitokosuke/jiyu's release.yml at refs/tags/{tag} signs; nothing was changed",
                actual.unwrap_or("missing")
            );
        }
    }
    Ok(())
}

pub fn check_statement(tag: &str, statement: &Statement, digest: &str) -> anyhow::Result<()> {
    if statement.type_ != Statement::TYPE_V1 {
        bail!(
            "the attestation of {tag} is a {} statement, not {}; nothing was changed",
            statement.type_,
            Statement::TYPE_V1
        );
    }
    if statement.predicate_type != PREDICATE_TYPE {
        bail!(
            "the attestation of {tag} is {}, not {PREDICATE_TYPE}; nothing was changed",
            statement.predicate_type
        );
    }
    let [subject] = statement.subject.as_slice() else {
        bail!(
            "the attestation of {tag} names {} files, not only {ARCHIVE}; nothing was changed",
            statement.subject.len()
        );
    };
    if subject.name != ARCHIVE {
        bail!(
            "the attestation of {tag} names {}, not {ARCHIVE}; nothing was changed",
            subject.name
        );
    }
    if subject.digest.sha256.as_ref().map(Sha256Hash::to_hex).as_deref() != Some(digest) {
        bail!("{ARCHIVE} of {tag} is not the file the release workflow attested; nothing was changed");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use sigstore_verify::SignedContent;
    use sigstore_verify::types::encoding::PayloadBytes;

    use super::*;

    const TAG: &str = "v0.3.0";

    fn claims() -> FulcioCiClaims {
        let mut claims = FulcioCiClaims::default();
        claims.build_signer_uri = Some(signer(TAG));
        claims.build_config_uri = Some(signer(TAG));
        claims.source_repository_ref = Some(format!("refs/tags/{TAG}"));
        claims.source_repository_identifier = Some(REPOSITORY_ID.to_owned());
        claims.source_repository_owner_identifier = Some(OWNER_ID.to_owned());
        claims.runner_environment = Some("github-hosted".to_owned());
        claims.build_trigger = Some("push".to_owned());
        claims
    }

    fn statement(predicate_type: &str, subjects: &[(&str, &str)]) -> Statement {
        let subject: Vec<_> = subjects
            .iter()
            .map(|(name, sha256)| serde_json::json!({ "name": name, "digest": { "sha256": sha256 } }))
            .collect();
        serde_json::from_value(serde_json::json!({
            "_type": "https://in-toto.io/Statement/v1",
            "subject": subject,
            "predicateType": predicate_type,
            "predicate": {},
        }))
        .unwrap()
    }

    fn refused(result: anyhow::Result<()>, needle: &str) {
        let message = result.unwrap_err().to_string();
        assert!(message.contains(needle), "{message}");
        assert!(message.contains("nothing was changed"), "{message}");
    }

    #[test]
    fn the_signer_is_the_release_workflow_at_the_exact_tag() {
        assert_eq!(
            signer("v0.2.0"),
            "https://github.com/naitokosuke/jiyu/.github/workflows/release.yml@refs/tags/v0.2.0"
        );
    }

    #[test]
    fn the_release_workflows_claims_pass() {
        check_claims(TAG, Some(&signer(TAG)), Some(ISSUER), &claims()).unwrap();
    }

    fn refused_with(needle: &str, change: impl FnOnce(&mut FulcioCiClaims)) {
        let mut claims = claims();
        change(&mut claims);
        refused(
            check_claims(TAG, Some(&signer(TAG)), Some(ISSUER), &claims),
            needle,
        );
    }

    #[test]
    fn each_claim_that_differs_is_refused() {
        let other = signer("v0.2.0");
        refused_with("1340210622", |c| {
            c.source_repository_identifier = Some("1340210622".to_owned());
        });
        refused_with("102337894", |c| {
            c.source_repository_owner_identifier = Some("102337894".to_owned());
        });
        refused_with("refs/heads/main", |c| {
            c.source_repository_ref = Some("refs/heads/main".to_owned());
        });
        refused_with("self-hosted", |c| {
            c.runner_environment = Some("self-hosted".to_owned());
        });
        refused_with("unnamed", |c| c.runner_environment = None);
        refused_with("workflow_dispatch", |c| {
            c.build_trigger = Some("workflow_dispatch".to_owned());
        });
        refused_with("other.yml", |c| {
            c.build_config_uri = Some(
                "https://github.com/naitokosuke/jiyu/.github/workflows/other.yml@refs/tags/v0.3.0".to_owned(),
            );
        });
        refused(check_claims(TAG, Some(&other), Some(ISSUER), &claims()), &other);
        refused(check_claims(TAG, None, Some(ISSUER), &claims()), "missing");
        refused(check_claims(TAG, Some(&signer(TAG)), None, &claims()), "missing");
        refused(
            check_claims(
                TAG,
                Some(&signer(TAG)),
                Some("https://accounts.google.com"),
                &claims(),
            ),
            "accounts.google.com",
        );
    }

    #[test]
    fn a_renamed_repository_with_the_right_ids_is_still_refused_by_name() {
        let renamed = "https://github.com/naitokosuke/jiyu2/.github/workflows/release.yml@refs/tags/v0.3.0";
        let mut claims = claims();
        claims.build_signer_uri = Some(renamed.to_owned());
        claims.build_config_uri = Some(renamed.to_owned());
        refused(check_claims(TAG, Some(renamed), Some(ISSUER), &claims), renamed);
    }

    #[test]
    fn another_tags_claims_are_refused() {
        refused(
            check_claims("v0.4.0", Some(&signer(TAG)), Some(ISSUER), &claims()),
            "v0.4.0",
        );
    }

    #[test]
    fn the_statement_must_name_only_the_archive_with_its_digest() {
        let digest = jiyu_pki::outbound::sha256_hex(b"jiyu");
        check_statement(TAG, &statement(PREDICATE_TYPE, &[(ARCHIVE, &digest)]), &digest).unwrap();
        let zeros = "0".repeat(64);
        refused(
            check_statement(
                TAG,
                &statement("https://spdx.dev/Document/v2.3", &[(ARCHIVE, &digest)]),
                &digest,
            ),
            "spdx",
        );
        refused(
            check_statement(
                TAG,
                &statement(PREDICATE_TYPE, &[(ARCHIVE, &digest), ("jiyu.cdx.json", &zeros)]),
                &digest,
            ),
            "2 files",
        );
        refused(
            check_statement(TAG, &statement(PREDICATE_TYPE, &[]), &digest),
            "0 files",
        );
        refused(
            check_statement(
                TAG,
                &statement(PREDICATE_TYPE, &[("jiyu.tar.gz", &digest)]),
                &digest,
            ),
            "jiyu.tar.gz",
        );
        refused(
            check_statement(TAG, &statement(PREDICATE_TYPE, &[(ARCHIVE, &zeros)]), &digest),
            "not the file the release workflow attested",
        );
        let mut old = statement(PREDICATE_TYPE, &[(ARCHIVE, &digest)]);
        old.type_ = "https://in-toto.io/Statement/v0.1".to_owned();
        refused(check_statement(TAG, &old, &digest), "Statement/v0.1");
    }

    #[test]
    fn something_that_is_not_a_bundle_is_refused_before_anything_else() {
        refused(verify(TAG, b"jiyu", b"{}"), "not a Sigstore bundle");
        refused(verify(TAG, b"jiyu", &[0xff, 0xfe]), "not a Sigstore bundle");
    }

    const V020_BUNDLE: &str = include_str!("../tests/fixtures/v0.2.0.sigstore.json");
    const V020_DIGEST: &str = "beafaea3c646a698a0083ce51c318f02c918ac4d34f688c19ad2f7323652c5c2";

    fn v020_without(pointer: &str, key: &str) -> Vec<u8> {
        let mut bundle: serde_json::Value = serde_json::from_str(V020_BUNDLE).unwrap();
        bundle
            .pointer_mut(pointer)
            .and_then(serde_json::Value::as_object_mut)
            .unwrap()
            .remove(key)
            .unwrap();
        serde_json::to_vec(&bundle).unwrap()
    }

    #[test]
    fn the_real_v020_bundle_verifies_for_its_archive_and_tag() {
        verify_digest("v0.2.0", V020_DIGEST, V020_BUNDLE.as_bytes()).unwrap();
    }

    #[test]
    fn the_real_v020_bundle_is_refused_for_another_tag() {
        refused(
            verify_digest("v0.3.0", V020_DIGEST, V020_BUNDLE.as_bytes()),
            "refs/tags/v0.2.0",
        );
    }

    #[test]
    fn the_real_v020_bundle_is_refused_for_another_archive() {
        let mut flipped = V020_DIGEST.to_owned();
        flipped.replace_range(0..1, "c");
        refused(
            verify_digest("v0.2.0", &flipped, V020_BUNDLE.as_bytes()),
            "not the file the release workflow attested",
        );
    }

    fn v020_flipped(pointer: &str, at: usize) -> Vec<u8> {
        let mut bundle: serde_json::Value = serde_json::from_str(V020_BUNDLE).unwrap();
        let field = bundle.pointer_mut(pointer).unwrap();
        let mut text = field.as_str().unwrap().to_owned();
        let flipped = if &text[at..=at] == "A" { "B" } else { "A" };
        text.replace_range(at..=at, flipped);
        *field = serde_json::Value::String(text);
        serde_json::to_vec(&bundle).unwrap()
    }

    #[test]
    fn the_real_v020_bundle_with_one_signature_byte_changed_is_refused() {
        refused(
            verify_digest(
                "v0.2.0",
                V020_DIGEST,
                &v020_flipped("/dsseEnvelope/signatures/0/sig", 20),
            ),
            "did not verify",
        );
    }

    fn refused_by_sigstore(result: anyhow::Result<()>) -> Error {
        let err = result.unwrap_err();
        assert!(
            err.to_string().contains("did not verify; nothing was changed"),
            "{err}"
        );
        err.downcast::<Error>().unwrap_or_else(|err| panic!("{err:?}"))
    }

    #[test]
    fn the_real_v020_bundle_with_its_statement_changed_fails_the_signature_check() {
        let mut bundle: serde_json::Value = serde_json::from_str(V020_BUNDLE).unwrap();
        let payload = bundle.pointer_mut("/dsseEnvelope/payload").unwrap();
        let decoded = PayloadBytes::from_base64(payload.as_str().unwrap()).unwrap();
        let mut statement: serde_json::Value = serde_json::from_slice(decoded.as_bytes()).unwrap();
        statement["predicate"]["buildDefinition"]["buildType"] = "https://example.com/other".into();
        *payload = PayloadBytes::new(serde_json::to_vec(&statement).unwrap())
            .to_base64()
            .into();

        let err = refused_by_sigstore(verify_digest(
            "v0.2.0",
            V020_DIGEST,
            &serde_json::to_vec(&bundle).unwrap(),
        ));

        assert!(
            matches!(
                err,
                Error::SignatureInvalid {
                    content: SignedContent::DsseEnvelope,
                    ..
                }
            ),
            "{err:?}"
        );
    }

    #[test]
    fn the_real_v020_bundle_without_its_log_entry_has_no_inclusion_proof() {
        let err = refused_by_sigstore(verify_digest(
            "v0.2.0",
            V020_DIGEST,
            &v020_without("/verificationMaterial", "tlogEntries"),
        ));

        assert!(
            matches!(
                err,
                Error::Bundle(sigstore_verify::bundle::Error::MissingInclusionProof(_))
            ),
            "{err:?}"
        );
    }

    #[test]
    fn the_real_v020_bundle_without_its_certificate_is_not_a_bundle() {
        refused(
            verify_digest(
                "v0.2.0",
                V020_DIGEST,
                &v020_without("/verificationMaterial", "certificate"),
            ),
            "is not a Sigstore bundle",
        );
    }

    fn v020_bundle_with(change: impl FnOnce(&mut serde_json::Value)) -> Bundle {
        let mut bundle: serde_json::Value = serde_json::from_str(V020_BUNDLE).unwrap();
        change(&mut bundle);
        Bundle::from_json(&bundle.to_string()).unwrap()
    }

    #[test]
    fn a_message_signature_bundle_holds_no_attestation() {
        let bundle = v020_bundle_with(|bundle| {
            let object = bundle.as_object_mut().unwrap();
            object.remove("dsseEnvelope");
            object.insert(
                "messageSignature".to_owned(),
                serde_json::json!({ "signature": "MEUCIQ==" }),
            );
        });
        let message = super::statement("v0.2.0", &bundle).unwrap_err().to_string();
        assert!(message.contains("holds no attestation"), "{message}");
    }

    #[test]
    fn an_envelope_that_is_not_an_in_toto_statement_is_refused() {
        let bundle = v020_bundle_with(|bundle| {
            bundle["dsseEnvelope"]["payloadType"] = serde_json::json!("text/plain");
        });
        let message = super::statement("v0.2.0", &bundle).unwrap_err().to_string();
        assert!(
            message.contains("text/plain, not an in-toto statement"),
            "{message}"
        );
    }

    #[test]
    fn another_issuer_is_named_in_the_refusal() {
        let err = Error::IssuerMismatch {
            expected: ISSUER.to_owned(),
            actual: Some("https://accounts.google.com".to_owned()),
        };
        let message = refusal("v0.2.0", err).to_string();
        assert!(message.contains("https://accounts.google.com"), "{message}");
        assert!(message.contains("nothing was changed"), "{message}");
    }
}

#[cfg(test)]
mod properties {
    use proptest::prelude::*;

    use super::*;

    proptest! {
        #![proptest_config(ProptestConfig { cases: 256, ..ProptestConfig::default() })]

        #[test]
        fn claims_pass_only_for_the_tag_they_were_issued_for(
            issued in "v[0-9]{1,2}\\.[0-9]{1,2}\\.[0-9]{1,2}",
            asked in "v[0-9]{1,2}\\.[0-9]{1,2}\\.[0-9]{1,2}",
        ) {
            let mut claims = FulcioCiClaims::default();
            claims.build_signer_uri = Some(signer(&issued));
            claims.build_config_uri = Some(signer(&issued));
            claims.source_repository_ref = Some(format!("refs/tags/{issued}"));
            claims.source_repository_identifier = Some(REPOSITORY_ID.to_owned());
            claims.source_repository_owner_identifier = Some(OWNER_ID.to_owned());
            claims.runner_environment = Some("github-hosted".to_owned());
            claims.build_trigger = Some("push".to_owned());
            prop_assert_eq!(check_claims(&asked, Some(&signer(&issued)), Some(ISSUER), &claims).is_ok(), issued == asked);
        }

        #[test]
        fn a_statement_passes_only_for_the_digest_it_names(
            named in prop::collection::vec(any::<u8>(), 0..32),
            downloaded in prop::collection::vec(any::<u8>(), 0..32),
        ) {
            let named = jiyu_pki::outbound::sha256_hex(&named);
            let downloaded = jiyu_pki::outbound::sha256_hex(&downloaded);
            let statement: Statement = serde_json::from_value(serde_json::json!({
                "_type": "https://in-toto.io/Statement/v1",
                "subject": [{ "name": ARCHIVE, "digest": { "sha256": named } }],
                "predicateType": PREDICATE_TYPE,
            }))
            .unwrap();
            prop_assert_eq!(check_statement("v1.0.0", &statement, &downloaded).is_ok(), named == downloaded);
        }
    }
}
