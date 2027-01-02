#include <limits.h>
#include <stddef.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

#include <openssl/bio.h>
#include <openssl/bn.h>
#include <openssl/ec.h>
#include <openssl/err.h>
#include <openssl/evp.h>
#include <openssl/objects.h>
#include <openssl/pem.h>
#include <openssl/rand.h>
#include <openssl/sha.h>
#include <openssl/x509.h>
#include <openssl/x509v3.h>

enum { held_nothing, held_key, held_cert };

struct slot {
    int kind;
    void *held;
};

static struct slot *slot(uint64_t handle) { return (struct slot *)(uintptr_t)handle; }

static X509 *cert(uint64_t handle) { return handle && slot(handle)->kind == held_cert ? slot(handle)->held : NULL; }

static EVP_PKEY *key(uint64_t handle) { return handle && slot(handle)->kind == held_key ? slot(handle)->held : NULL; }

static uint32_t hold(uint64_t handle, int kind, void *made) {
    ERR_clear_error();
    if (!made) return 0;
    if (!handle || slot(handle)->kind != held_nothing) {
        if (kind == held_key) EVP_PKEY_free(made);
        if (kind == held_cert) X509_free(made);
        return 0;
    }
    slot(handle)->kind = kind;
    slot(handle)->held = made;
    return 1;
}

static int fits(size_t len) { return len <= INT_MAX; }

static uint32_t drained(BIO *memory, uint8_t *out, size_t room) {
    char *data = NULL;
    long len = memory ? BIO_get_mem_data(memory, &data) : 0;
    uint32_t written = 0;
    if (len > 0 && (size_t)len <= room) {
        memcpy(out, data, (size_t)len);
        written = (uint32_t)len;
    }
    BIO_free(memory);
    ERR_clear_error();
    return written;
}

static int text_of(char *text, size_t room, const uint8_t *data, size_t len) {
    if (len >= room || memchr(data, 0, len)) return 0;
    memcpy(text, data, len);
    text[len] = 0;
    return 1;
}

uint64_t jiyu_pki_now(void) { return (uint64_t)time(NULL); }

uint64_t jiyu_pki_slot(void) { return (uint64_t)(uintptr_t)calloc(1, sizeof(struct slot)); }

uint32_t jiyu_pki_free(uint64_t handle) {
    if (!handle) return 0;
    if (slot(handle)->kind == held_key) EVP_PKEY_free(slot(handle)->held);
    if (slot(handle)->kind == held_cert) X509_free(slot(handle)->held);
    free(slot(handle));
    return 1;
}

uint32_t jiyu_pki_key_new(uint64_t into) { return hold(into, held_key, EVP_EC_gen("P-256")); }

uint32_t jiyu_pki_key_read(uint64_t into, const uint8_t *pem, size_t len) {
    BIO *source = fits(len) ? BIO_new_mem_buf(pem, (int)len) : NULL;
    EVP_PKEY *read = source ? PEM_read_bio_PrivateKey(source, NULL, NULL, NULL) : NULL;
    BIO_free(source);
    return hold(into, held_key, read);
}

uint32_t jiyu_pki_key_pem(uint8_t *out, size_t room, uint64_t of) {
    BIO *memory = key(of) ? BIO_new(BIO_s_mem()) : NULL;
    if (memory && PEM_write_bio_PKCS8PrivateKey(memory, key(of), NULL, NULL, 0, NULL, NULL) != 1) {
        BIO_free(memory);
        memory = NULL;
    }
    return drained(memory, out, room);
}

uint32_t jiyu_pki_cert_new(uint64_t into) {
    X509 *made = X509_new();
    uint8_t serial[20];
    BIGNUM *number = NULL;
    int ready = made && X509_set_version(made, X509_VERSION_3) == 1 && RAND_bytes(serial, sizeof serial) == 1;
    if (ready) {
        serial[0] &= 0x7f;
        number = BN_bin2bn(serial, sizeof serial, NULL);
        ready = number && BN_to_ASN1_INTEGER(number, X509_get_serialNumber(made)) != NULL;
    }
    BN_free(number);
    if (!ready) {
        X509_free(made);
        made = NULL;
    }
    return hold(into, held_cert, made);
}

uint32_t jiyu_pki_cert_read(uint64_t into, const uint8_t *pem, size_t len) {
    BIO *source = fits(len) ? BIO_new_mem_buf(pem, (int)len) : NULL;
    char *label = NULL;
    char *header = NULL;
    unsigned char *der = NULL;
    long size = 0;
    X509 *read = NULL;
    if (source && PEM_read_bio(source, &label, &header, &der, &size) == 1 && strcmp(label, "CERTIFICATE") == 0) {
        const unsigned char *at = der;
        read = d2i_X509(NULL, &at, size);
        if (read && at != der + size) {
            X509_free(read);
            read = NULL;
        }
    }
    OPENSSL_free(label);
    OPENSSL_free(header);
    OPENSSL_free(der);
    BIO_free(source);
    return hold(into, held_cert, read);
}

uint32_t jiyu_pki_cert_pem(uint8_t *out, size_t room, uint64_t of) {
    BIO *memory = cert(of) ? BIO_new(BIO_s_mem()) : NULL;
    if (memory && PEM_write_bio_X509(memory, cert(of)) != 1) {
        BIO_free(memory);
        memory = NULL;
    }
    return drained(memory, out, room);
}

uint32_t jiyu_pki_cert_named(uint64_t of, uint32_t field, const uint8_t *value, size_t len) {
    int nid = field == 0 ? NID_commonName : field == 1 ? NID_organizationName : NID_undef;
    int added = cert(of) && nid != NID_undef && fits(len) &&
                X509_NAME_add_entry_by_NID(X509_get_subject_name(cert(of)), nid, MBSTRING_UTF8, value, (int)len, -1, 0) == 1;
    ERR_clear_error();
    return added ? 1 : 0;
}

uint32_t jiyu_pki_cert_issued_by(uint64_t of, uint64_t issuer) {
    int set = cert(of) && cert(issuer) && X509_set_issuer_name(cert(of), X509_get_subject_name(cert(issuer))) == 1;
    ERR_clear_error();
    return set ? 1 : 0;
}

uint32_t jiyu_pki_cert_starts(uint64_t of, uint64_t not_before) {
    int set = cert(of) && ASN1_TIME_set(X509_getm_notBefore(cert(of)), (time_t)not_before) != NULL;
    ERR_clear_error();
    return set ? 1 : 0;
}

uint32_t jiyu_pki_cert_ends(uint64_t of, uint64_t not_after) {
    int set = cert(of) && ASN1_TIME_set(X509_getm_notAfter(cert(of)), (time_t)not_after) != NULL;
    ERR_clear_error();
    return set ? 1 : 0;
}

uint32_t jiyu_pki_cert_holds(uint64_t of, uint64_t its_key) {
    int set = cert(of) && key(its_key) && X509_set_pubkey(cert(of), key(its_key)) == 1;
    ERR_clear_error();
    return set ? 1 : 0;
}

static int extension(uint32_t which) {
    switch (which) {
    case 0:
        return NID_basic_constraints;
    case 1:
        return NID_key_usage;
    case 2:
        return NID_ext_key_usage;
    case 3:
        return NID_name_constraints;
    case 5:
        return NID_subject_key_identifier;
    default:
        return NID_undef;
    }
}

uint32_t jiyu_pki_cert_extended(uint64_t of, uint32_t which, const uint8_t *value, size_t len) {
    char text[4096];
    int nid = extension(which);
    if (!cert(of) || nid == NID_undef || !text_of(text, sizeof text, value, len)) return 0;
    X509V3_CTX context;
    X509V3_set_ctx(&context, NULL, cert(of), NULL, NULL, 0);
    X509_EXTENSION *made = X509V3_EXT_nconf_nid(NULL, &context, nid, text);
    int added = made && X509_add_ext(cert(of), made, -1) == 1;
    X509_EXTENSION_free(made);
    ERR_clear_error();
    return added ? 1 : 0;
}

uint32_t jiyu_pki_cert_answers_to(uint64_t of, uint32_t kind, const uint8_t *value, size_t len) {
    char text[512];
    if (!cert(of) || kind > 1 || len == 0 || !text_of(text, sizeof text, value, len)) return 0;
    GENERAL_NAMES *names = sk_GENERAL_NAME_new_null();
    GENERAL_NAME *name = GENERAL_NAME_new();
    int added = 0;
    if (names && name && kind == 0) {
        ASN1_IA5STRING *host = ASN1_IA5STRING_new();
        if (host && ASN1_STRING_set(host, text, (int)len) == 1) {
            GENERAL_NAME_set0_value(name, GEN_DNS, host);
            added = 1;
        } else {
            ASN1_IA5STRING_free(host);
        }
    }
    if (names && name && kind == 1) {
        ASN1_OCTET_STRING *address = a2i_IPADDRESS(text);
        if (address) {
            GENERAL_NAME_set0_value(name, GEN_IPADD, address);
            added = 1;
        }
    }
    if (added && sk_GENERAL_NAME_push(names, name) > 0) {
        name = NULL;
        added = X509_add1_ext_i2d(cert(of), NID_subject_alt_name, names, 0, X509V3_ADD_APPEND) == 1;
    } else {
        added = 0;
    }
    GENERAL_NAME_free(name);
    GENERAL_NAMES_free(names);
    ERR_clear_error();
    return added ? 1 : 0;
}

uint32_t jiyu_pki_cert_sign(uint64_t of, uint64_t with) {
    int done = cert(of) && key(with) && X509_sign(cert(of), key(with), EVP_sha256()) > 0;
    ERR_clear_error();
    return done ? 1 : 0;
}

uint32_t jiyu_pki_cert_signed_by(uint64_t of, uint64_t issuer) {
    int verified = cert(of) && cert(issuer) && X509_verify(cert(of), X509_get0_pubkey(cert(issuer))) == 1;
    ERR_clear_error();
    return verified ? 1 : 0;
}

uint32_t jiyu_pki_cert_key_is(uint64_t of, uint64_t its_key) {
    int same = cert(of) && key(its_key) && EVP_PKEY_eq(X509_get0_pubkey(cert(of)), key(its_key)) == 1;
    ERR_clear_error();
    return same ? 1 : 0;
}

uint32_t jiyu_pki_cert_pin(uint8_t *out, size_t room, uint64_t of) {
    uint8_t *spki = NULL;
    int len = cert(of) ? i2d_X509_PUBKEY(X509_get_X509_PUBKEY(cert(of)), &spki) : 0;
    uint8_t digest[SHA256_DIGEST_LENGTH];
    uint32_t written = 0;
    if (len > 0 && room >= 45 && SHA256(spki, (size_t)len, digest)) {
        uint8_t encoded[45];
        written = (uint32_t)EVP_EncodeBlock(encoded, digest, sizeof digest);
        memcpy(out, encoded, written);
    }
    OPENSSL_free(spki);
    ERR_clear_error();
    return written;
}

static void names(BIO *memory, X509_NAME *name, int nid) {
    for (int at = X509_NAME_get_index_by_NID(name, nid, -1); at >= 0; at = X509_NAME_get_index_by_NID(name, nid, at)) {
        unsigned char *text = NULL;
        int len = ASN1_STRING_to_UTF8(&text, X509_NAME_ENTRY_get_data(X509_NAME_get_entry(name, at)));
        if (len >= 0) BIO_write(memory, text, len);
        BIO_write(memory, "\n", 1);
        OPENSSL_free(text);
    }
}

static void general(BIO *memory, const GENERAL_NAME *name) {
    if (name->type == GEN_DNS) {
        BIO_printf(memory, "dns:%.*s\n", ASN1_STRING_length(name->d.dNSName), (const char *)ASN1_STRING_get0_data(name->d.dNSName));
    } else if (name->type == GEN_IPADD) {
        BIO_puts(memory, "ip:");
        const unsigned char *bytes = ASN1_STRING_get0_data(name->d.iPAddress);
        for (int at = 0; at < ASN1_STRING_length(name->d.iPAddress); at++) BIO_printf(memory, "%02x", bytes[at]);
        BIO_puts(memory, "\n");
    } else {
        BIO_printf(memory, "other:%d\n", name->type);
    }
}

static void subtrees(BIO *memory, STACK_OF(GENERAL_SUBTREE) *trees) {
    for (int at = 0; at < sk_GENERAL_SUBTREE_num(trees); at++) general(memory, sk_GENERAL_SUBTREE_value(trees, at)->base);
}

static void usages(BIO *memory, X509 *of) {
    EXTENDED_KEY_USAGE *usage = X509_get_ext_d2i(of, NID_ext_key_usage, NULL, NULL);
    for (int at = 0; at < sk_ASN1_OBJECT_num(usage); at++) {
        char text[128];
        OBJ_obj2txt(text, sizeof text, sk_ASN1_OBJECT_value(usage, at), 1);
        BIO_printf(memory, "%s\n", text);
    }
    EXTENDED_KEY_USAGE_free(usage);
}

static void alternatives(BIO *memory, X509 *of) {
    GENERAL_NAMES *found = X509_get_ext_d2i(of, NID_subject_alt_name, NULL, NULL);
    for (int at = 0; at < sk_GENERAL_NAME_num(found); at++) general(memory, sk_GENERAL_NAME_value(found, at));
    GENERAL_NAMES_free(found);
}

static void criticals(BIO *memory, X509 *of) {
    for (int at = 0; at < X509_get_ext_count(of); at++) {
        X509_EXTENSION *found = X509_get_ext(of, at);
        char text[128];
        OBJ_obj2txt(text, sizeof text, X509_EXTENSION_get_object(found), 1);
        BIO_printf(memory, "%s:%d\n", text, X509_EXTENSION_get_critical(found));
    }
}

static void key_kind(BIO *memory, X509 *of) {
    EVP_PKEY *held = X509_get0_pubkey(of);
    char group[64] = "";
    size_t len = 0;
    if (held) EVP_PKEY_get_utf8_string_param(held, "group", group, sizeof group, &len);
    BIO_printf(memory, "%s %s", held ? OBJ_nid2sn(EVP_PKEY_get_base_id(held)) : "none", group);
}

static void moment(BIO *memory, const ASN1_TIME *at) {
    struct tm parts;
    if (ASN1_TIME_to_tm(at, &parts) == 1) BIO_printf(memory, "%lld", (long long)timegm(&parts));
}

uint32_t jiyu_pki_cert_says(uint8_t *out, size_t room, uint64_t of, uint32_t what) {
    X509 *it = cert(of);
    BIO *memory = it ? BIO_new(BIO_s_mem()) : NULL;
    if (!memory) return 0;
    NAME_CONSTRAINTS *constraints = NULL;
    switch (what) {
    case 0:
        names(memory, X509_get_subject_name(it), NID_commonName);
        break;
    case 1:
        names(memory, X509_get_subject_name(it), NID_organizationName);
        break;
    case 2:
        BIO_puts(memory, X509_NAME_cmp(X509_get_subject_name(it), X509_get_issuer_name(it)) == 0 ? "1" : "0");
        break;
    case 3:
        BIO_puts(memory, OBJ_nid2sn(X509_get_signature_nid(it)));
        break;
    case 4:
        BIO_printf(memory, "%d %ld", X509_check_ca(it), X509_get_pathlen(it));
        break;
    case 5:
    case 6:
        constraints = X509_get_ext_d2i(it, NID_name_constraints, NULL, NULL);
        if (constraints) subtrees(memory, what == 5 ? constraints->permittedSubtrees : constraints->excludedSubtrees);
        NAME_CONSTRAINTS_free(constraints);
        break;
    case 7:
        alternatives(memory, it);
        break;
    case 8:
        BIO_printf(memory, "%u", X509_get_key_usage(it));
        break;
    case 9:
        usages(memory, it);
        break;
    case 10:
        moment(memory, X509_get0_notBefore(it));
        break;
    case 11:
        moment(memory, X509_get0_notAfter(it));
        break;
    case 12:
        criticals(memory, it);
        break;
    case 13:
        key_kind(memory, it);
        break;
    case 14:
        BIO_printf(memory, "%ld", X509_get_version(it));
        break;
    default:
        break;
    }
    return drained(memory, out, room);
}

uint32_t jiyu_pki_checked(uint64_t leaf, uint64_t intermediate, uint64_t root, uint64_t at, const uint8_t *name, size_t len) {
    char text[512];
    if (!cert(leaf) || !cert(intermediate) || !cert(root) || len == 0 || !text_of(text, sizeof text, name, len)) return UINT32_MAX;
    X509_STORE *trusted = X509_STORE_new();
    X509_STORE_CTX *check = X509_STORE_CTX_new();
    STACK_OF(X509) *between = sk_X509_new_null();
    uint32_t verdict = UINT32_MAX;
    if (trusted && check && between && X509_STORE_add_cert(trusted, cert(root)) == 1 && sk_X509_push(between, cert(intermediate)) > 0 &&
        X509_STORE_CTX_init(check, trusted, cert(leaf), between) == 1) {
        X509_VERIFY_PARAM *rules = X509_STORE_CTX_get0_param(check);
        X509_VERIFY_PARAM_set_time(rules, (time_t)at);
        X509_VERIFY_PARAM_set_purpose(rules, X509_PURPOSE_SSL_SERVER);
        X509_VERIFY_PARAM_set_hostflags(rules, X509_CHECK_FLAG_NEVER_CHECK_SUBJECT);
        int named = X509_VERIFY_PARAM_set1_ip_asc(rules, text) == 1 || X509_VERIFY_PARAM_set1_host(rules, text, 0) == 1;
        if (named) verdict = X509_verify_cert(check) == 1 ? 0 : (uint32_t)X509_STORE_CTX_get_error(check);
    }
    sk_X509_free(between);
    X509_STORE_CTX_free(check);
    X509_STORE_free(trusted);
    ERR_clear_error();
    return verdict;
}
