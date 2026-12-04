//! Signing keys held in the Secure Enclave (ADR 0043).
//!
//! The key is made inside the enclave and never leaves it. What comes back
//! is a blob the enclave wrapped with a key of its own, which only this
//! Mac's enclave can open again; jiyu keeps that blob in a file the way it
//! used to keep the key. A copy of the file is worth nothing anywhere else.
//!
//! The key is not kept in the keychain. That would need the data protection
//! keychain, which only a binary with a provisioning profile may use, and
//! jiyu is signed ad hoc (ADR 0019). The wrapped blob needs no entitlement.

use std::fmt;

/// Why the enclave could not make, open or use a key.
#[derive(Debug, thiserror::Error)]
pub enum EnclaveError {
    #[error("this machine has no Secure Enclave jiyu can use")]
    Unavailable,
    #[error("the Secure Enclave refused to {action} (OSStatus {code})")]
    Refused { action: &'static str, code: i64 },
}

/// A P-256 key in the enclave.
pub struct Key {
    #[cfg(target_os = "macos")]
    handle: macos::Owned,
    blob: Vec<u8>,
    public: Vec<u8>,
}

impl fmt::Debug for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Key").finish_non_exhaustive()
    }
}

impl Key {
    /// What to write down to open the key again with [`load`].
    pub fn blob(&self) -> &[u8] {
        &self.blob
    }

    /// The public key as an uncompressed point: `04 || X || Y`.
    pub fn public_key(&self) -> &[u8] {
        &self.public
    }
}

#[cfg(target_os = "macos")]
pub use macos::{generate, load};

#[cfg(not(target_os = "macos"))]
pub fn generate() -> Result<Key, EnclaveError> {
    Err(EnclaveError::Unavailable)
}

#[cfg(not(target_os = "macos"))]
pub fn load(_blob: &[u8]) -> Result<Key, EnclaveError> {
    Err(EnclaveError::Unavailable)
}

#[cfg(not(target_os = "macos"))]
impl Key {
    pub fn sign(&self, _message: &[u8]) -> Result<Vec<u8>, EnclaveError> {
        Err(EnclaveError::Unavailable)
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use std::ffi::{c_char, c_void};
    use std::ptr;

    use super::{EnclaveError, Key};

    type CFTypeRef = *const c_void;
    type CFIndex = isize;
    type CFErrorRef = *mut c_void;

    #[repr(C)]
    struct CallBacks {
        _private: [u8; 0],
    }

    const NUMBER_SINT32: CFIndex = 3;
    const STRING_UTF8: u32 = 0x0800_0100;
    const PRIVATE_KEY_USAGE: u64 = 1 << 30;
    /// `errSecUnimplemented`, and the codes the enclave answers with on a
    /// Mac that has none.
    const NO_ENCLAVE: [i64; 2] = [-4, -34018];

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        static kCFTypeDictionaryKeyCallBacks: CallBacks;
        static kCFTypeDictionaryValueCallBacks: CallBacks;
        static kCFBooleanFalse: CFTypeRef;
        fn CFRelease(cf: CFTypeRef);
        fn CFDictionaryCreateMutable(
            allocator: CFTypeRef,
            capacity: CFIndex,
            keys: *const CallBacks,
            values: *const CallBacks,
        ) -> *mut c_void;
        fn CFDictionarySetValue(dict: *mut c_void, key: CFTypeRef, value: CFTypeRef);
        fn CFDictionaryGetValue(dict: CFTypeRef, key: CFTypeRef) -> CFTypeRef;
        fn CFNumberCreate(allocator: CFTypeRef, kind: CFIndex, value: *const c_void) -> CFTypeRef;
        fn CFDataCreate(allocator: CFTypeRef, bytes: *const u8, length: CFIndex) -> CFTypeRef;
        fn CFDataGetBytePtr(data: CFTypeRef) -> *const u8;
        fn CFDataGetLength(data: CFTypeRef) -> CFIndex;
        fn CFStringCreateWithCString(allocator: CFTypeRef, text: *const c_char, encoding: u32) -> CFTypeRef;
        fn CFErrorGetCode(error: CFErrorRef) -> CFIndex;
    }

    #[link(name = "Security", kind = "framework")]
    unsafe extern "C" {
        static kSecAttrKeyType: CFTypeRef;
        static kSecAttrKeyTypeECSECPrimeRandom: CFTypeRef;
        static kSecAttrKeySizeInBits: CFTypeRef;
        static kSecAttrKeyClass: CFTypeRef;
        static kSecAttrKeyClassPrivate: CFTypeRef;
        static kSecAttrTokenID: CFTypeRef;
        static kSecAttrTokenIDSecureEnclave: CFTypeRef;
        static kSecAttrIsPermanent: CFTypeRef;
        static kSecAttrAccessControl: CFTypeRef;
        static kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly: CFTypeRef;
        static kSecPrivateKeyAttrs: CFTypeRef;
        static kSecKeyAlgorithmECDSASignatureMessageX962SHA256: CFTypeRef;
        fn SecAccessControlCreateWithFlags(
            allocator: CFTypeRef,
            protection: CFTypeRef,
            flags: u64,
            error: *mut CFErrorRef,
        ) -> CFTypeRef;
        fn SecKeyCreateRandomKey(parameters: CFTypeRef, error: *mut CFErrorRef) -> CFTypeRef;
        fn SecKeyCreateWithData(data: CFTypeRef, attributes: CFTypeRef, error: *mut CFErrorRef) -> CFTypeRef;
        fn SecKeyCopyAttributes(key: CFTypeRef) -> CFTypeRef;
        fn SecKeyCopyPublicKey(key: CFTypeRef) -> CFTypeRef;
        fn SecKeyCopyExternalRepresentation(key: CFTypeRef, error: *mut CFErrorRef) -> CFTypeRef;
        fn SecKeyCreateSignature(
            key: CFTypeRef,
            algorithm: CFTypeRef,
            data: CFTypeRef,
            error: *mut CFErrorRef,
        ) -> CFTypeRef;
    }

    /// A Core Foundation object this code holds one reference to.
    pub(super) struct Owned(CFTypeRef);

    // SAFETY: Core Foundation objects are reference counted atomically, and
    // SecKey may be used from any thread.
    unsafe impl Send for Owned {}
    // SAFETY: as above; nothing here mutates the object after it is made.
    unsafe impl Sync for Owned {}

    impl Owned {
        /// Takes a reference returned by a Create or Copy function, or the
        /// error that made it null.
        fn new(object: CFTypeRef, action: &'static str, error: CFErrorRef) -> Result<Self, EnclaveError> {
            if !object.is_null() {
                return Ok(Self(object));
            }
            let code = if error.is_null() {
                0
            } else {
                // SAFETY: a non-null error is a CFError the call handed over,
                // which this function owns and releases.
                unsafe {
                    let code = CFErrorGetCode(error) as i64;
                    CFRelease(error.cast_const());
                    code
                }
            };
            if NO_ENCLAVE.contains(&code) {
                return Err(EnclaveError::Unavailable);
            }
            Err(EnclaveError::Refused { action, code })
        }

        fn bytes(&self) -> Vec<u8> {
            // SAFETY: only called on CFData objects; the pointer stays valid
            // while self holds the data.
            unsafe {
                let length = usize::try_from(CFDataGetLength(self.0)).unwrap_or(0);
                std::slice::from_raw_parts(CFDataGetBytePtr(self.0), length).to_vec()
            }
        }
    }

    impl Drop for Owned {
        fn drop(&mut self) {
            // SAFETY: self holds exactly one reference.
            unsafe { CFRelease(self.0) }
        }
    }

    fn data(bytes: &[u8]) -> Owned {
        // SAFETY: CFDataCreate copies the bytes.
        Owned(unsafe { CFDataCreate(ptr::null(), bytes.as_ptr(), bytes.len().cast_signed()) })
    }

    fn dictionary() -> Owned {
        // SAFETY: the standard callbacks retain what goes in.
        Owned(unsafe {
            CFDictionaryCreateMutable(
                ptr::null(),
                0,
                &raw const kCFTypeDictionaryKeyCallBacks,
                &raw const kCFTypeDictionaryValueCallBacks,
            )
        })
    }

    fn set(dict: &Owned, key: CFTypeRef, value: CFTypeRef) {
        // SAFETY: dict is a mutable dictionary from [`dictionary`]; key and
        // value are live CF objects, which it retains.
        unsafe { CFDictionarySetValue(dict.0.cast_mut(), key, value) }
    }

    /// The name of the attribute that holds the wrapped key. Apple does not
    /// export a constant for it; `CryptoKit`'s `dataRepresentation` is the same
    /// bytes.
    fn token_object_id() -> Owned {
        // SAFETY: a NUL-terminated literal.
        Owned(unsafe { CFStringCreateWithCString(ptr::null(), c"toid".as_ptr(), STRING_UTF8) })
    }

    fn finish(key: Owned, blob: Vec<u8>) -> Result<Key, EnclaveError> {
        let mut error = ptr::null_mut();
        // SAFETY: key is a private SecKey.
        let public = Owned::new(
            unsafe { SecKeyCopyPublicKey(key.0) },
            "give the public key",
            error,
        )?;
        // SAFETY: public is a SecKey; error is written only on failure.
        let point = Owned::new(
            unsafe { SecKeyCopyExternalRepresentation(public.0, &raw mut error) },
            "export the public key",
            error,
        )?;
        Ok(Key {
            handle: key,
            blob,
            public: point.bytes(),
        })
    }

    /// A new key, made inside the enclave.
    pub fn generate() -> Result<Key, EnclaveError> {
        let mut error = ptr::null_mut();
        // SAFETY: the constants are Security's own; error is written only
        // on failure. Using the key needs no user presence: the daemon signs
        // leaves with nobody at the keyboard.
        let access = Owned::new(
            unsafe {
                SecAccessControlCreateWithFlags(
                    ptr::null(),
                    kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly,
                    PRIVATE_KEY_USAGE,
                    &raw mut error,
                )
            },
            "describe the key's access",
            error,
        )?;
        let bits: i32 = 256;
        // SAFETY: CFNumberCreate copies the value.
        let bits = Owned(unsafe { CFNumberCreate(ptr::null(), NUMBER_SINT32, (&raw const bits).cast()) });
        let private = dictionary();
        let params = dictionary();
        // SAFETY: reading Security's exported constants.
        unsafe {
            set(&private, kSecAttrIsPermanent, kCFBooleanFalse);
            set(&private, kSecAttrAccessControl, access.0);
            set(&params, kSecAttrKeyType, kSecAttrKeyTypeECSECPrimeRandom);
            set(&params, kSecAttrKeySizeInBits, bits.0);
            set(&params, kSecAttrTokenID, kSecAttrTokenIDSecureEnclave);
            set(&params, kSecPrivateKeyAttrs, private.0);
        }
        // SAFETY: params is a dictionary of the attributes above.
        let key = Owned::new(
            unsafe { SecKeyCreateRandomKey(params.0, &raw mut error) },
            "make a key",
            error,
        )?;
        // SAFETY: key is a SecKey; the attributes dictionary is ours to release.
        let attributes = Owned::new(
            unsafe { SecKeyCopyAttributes(key.0) },
            "describe the key",
            ptr::null_mut(),
        )?;
        let name = token_object_id();
        // SAFETY: a lookup in a live dictionary; the value is borrowed.
        let wrapped = unsafe { CFDictionaryGetValue(attributes.0, name.0) };
        if wrapped.is_null() {
            return Err(EnclaveError::Refused {
                action: "hand over the wrapped key",
                code: 0,
            });
        }
        // SAFETY: the value of `toid` is CFData; it is read while
        // attributes still holds it, and not released here.
        let blob = unsafe {
            let length = usize::try_from(CFDataGetLength(wrapped)).unwrap_or(0);
            std::slice::from_raw_parts(CFDataGetBytePtr(wrapped), length).to_vec()
        };
        finish(key, blob)
    }

    /// Opens a key [`generate`] made on this Mac.
    pub fn load(blob: &[u8]) -> Result<Key, EnclaveError> {
        let attributes = dictionary();
        let name = token_object_id();
        let wrapped = data(blob);
        // SAFETY: reading Security's exported constants.
        unsafe {
            set(&attributes, kSecAttrKeyType, kSecAttrKeyTypeECSECPrimeRandom);
            set(&attributes, kSecAttrKeyClass, kSecAttrKeyClassPrivate);
            set(&attributes, kSecAttrTokenID, kSecAttrTokenIDSecureEnclave);
        }
        set(&attributes, name.0, wrapped.0);
        let empty = data(&[]);
        let mut error = ptr::null_mut();
        // SAFETY: the key material is named by the attributes, so the data
        // argument is empty; error is written only on failure.
        let key = Owned::new(
            unsafe { SecKeyCreateWithData(empty.0, attributes.0, &raw mut error) },
            "open the key",
            error,
        )?;
        finish(key, blob.to_vec())
    }

    impl Key {
        /// An ECDSA signature over the SHA-256 of `message`, DER encoded as
        /// X.509 expects it.
        pub fn sign(&self, message: &[u8]) -> Result<Vec<u8>, EnclaveError> {
            let message = data(message);
            let mut error = ptr::null_mut();
            // SAFETY: a private SecKey, an algorithm constant and CFData;
            // error is written only on failure.
            let signature = Owned::new(
                unsafe {
                    SecKeyCreateSignature(
                        self.handle.0,
                        kSecKeyAlgorithmECDSASignatureMessageX962SHA256,
                        message.0,
                        &raw mut error,
                    )
                },
                "sign",
                error,
            )?;
            Ok(signature.bytes())
        }
    }

    #[cfg(test)]
    mod tests {
        use super::{generate, load};

        #[test]
        fn a_key_opened_again_signs_as_the_one_made() {
            let Ok(made) = generate() else {
                return; // No enclave here: nothing to check.
            };
            assert_eq!(made.public_key().len(), 65);
            let opened = load(made.blob()).expect("the enclave opens its own blob");
            assert_eq!(opened.public_key(), made.public_key());

            // A DER SEQUENCE. That it verifies under the public key is what
            // jiyu-pki's tests check, by verifying the chains it signs: this
            // crate stays free of C crypto so that CI can type-check it for
            // macOS from Linux.
            let signature = opened.sign(b"jiyu").expect("a signature");
            assert_eq!(signature.first(), Some(&0x30));
        }

        #[test]
        fn a_blob_from_elsewhere_does_not_open() {
            assert!(load(&[0; 64]).is_err());
        }
    }
}
