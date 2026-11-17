//! The cryptographic primitives Zoom-Rust needs, implemented from the published
//! algorithms so the workspace has no third-party dependencies.
//!
//! The APK reaches for `libssl_sb.so`, `libcrypto_sb.so`, `libsodium.so` and
//! `libzoombase_crypto_shared.so` for the same jobs. This crate provides the
//! subset a server needs: content digests, a message authentication code, a
//! password-based key derivation function for stored credentials, base64 for
//! transporting binary values inside JSON, and a source of OS entropy.
//!
//! Nothing here is novel; the point is that the primitives are standard and
//! testable against their published vectors.

mod base64;
mod pbkdf2;
mod sha256;

pub use base64::{base64_decode, base64_encode, Base64Error};
pub use pbkdf2::{hash_password, password_len_limit, verify_password, Pbkdf2};
pub use sha256::{hmac_sha256, sha256, Sha256};

/// Compare two byte strings without leaking where they first differ.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Fill `buf` with bytes from the operating system's entropy source.
///
/// On Windows this calls `BCryptGenRandom` with the system-preferred RNG; on
/// Unix-like systems it reads `/dev/urandom`. A failure is surfaced rather than
/// silently falling back to a weaker source.
pub fn os_random(buf: &mut [u8]) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        // BCryptGenRandom(NULL, buf, len, BCRYPT_USE_SYSTEM_PREFERRED_RNG)
        const BCRYPT_USE_SYSTEM_PREFERRED_RNG: u32 = 0x0000_0002;
        #[link(name = "bcrypt")]
        extern "system" {
            fn BCryptGenRandom(
                algo: *mut core::ffi::c_void,
                buffer: *mut u8,
                len: u32,
                flags: u32,
            ) -> i32;
        }
        if buf.is_empty() {
            return Ok(());
        }
        let status = unsafe {
            BCryptGenRandom(
                core::ptr::null_mut(),
                buf.as_mut_ptr(),
                buf.len() as u32,
                BCRYPT_USE_SYSTEM_PREFERRED_RNG,
            )
        };
        if status < 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Other,
                format!("BCryptGenRandom failed with status {status:#x}"),
            ));
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        use std::io::Read;
        let mut f = std::fs::File::open("/dev/urandom")?;
        f.read_exact(buf)
    }
}

/// A fresh random value, base64-encoded, suitable for an identifier.
pub fn random_id(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    // A failure here means the OS has no entropy source; that is not something
    // to paper over with a predictable value, so it is a hard error upstream.
    if os_random(&mut buf).is_err() {
        panic!("the operating system entropy source is unavailable");
    }
    base64_encode(&buf)
        .trim_end_matches('=')
        .replace('+', "-")
        .replace('/', "_")
}

/// A fresh random integer, for seeding identifiers that must not collide.
pub fn random_u64() -> u64 {
    let mut buf = [0u8; 8];
    if os_random(&mut buf).is_err() {
        panic!("the operating system entropy source is unavailable");
    }
    u64::from_le_bytes(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn sha256_matches_published_vectors() {
        assert_eq!(
            hex(&sha256(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            hex(&sha256(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        // Longer than one 64-byte block, to exercise the padding path.
        assert_eq!(
            hex(&sha256(
                b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
            )),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn streaming_sha256_equals_one_shot() {
        let data: Vec<u8> = (0u8..=255).cycle().take(10_000).collect();
        let mut hasher = Sha256::new();
        for chunk in data.chunks(7) {
            hasher.update(chunk);
        }
        assert_eq!(hasher.finish(), sha256(&data));
    }

    #[test]
    fn hmac_sha256_matches_rfc4231() {
        let key = [0x0bu8; 20];
        assert_eq!(
            hex(&hmac_sha256(&key, b"Hi There")),
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
        );
        // RFC 4231 case 2.
        assert_eq!(
            hex(&hmac_sha256(b"Jefe", b"what do ya want for nothing?")),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }

    #[test]
    fn pbkdf2_matches_published_vector() {
        let dk = Pbkdf2::derive(b"password", b"salt", 1, 32);
        assert_eq!(
            hex(&dk),
            "120fb6cffcf8b32c43e7225256c4f837a86548c92ccc35480805987cb70be17b"
        );
        let dk2 = Pbkdf2::derive(b"password", b"salt", 4096, 32);
        assert_eq!(
            hex(&dk2),
            "c5e478d59288c841aa530db6845c4c8d962893a001ce4e11a4963873aa98134a"
        );
    }

    #[test]
    fn base64_round_trips_and_rejects_bad_input() {
        for case in [
            &b""[..],
            &b"f"[..],
            &b"fo"[..],
            &b"foo"[..],
            &b"foob"[..],
            &b"fooba"[..],
            &b"foobar"[..],
            &[0u8, 255, 128, 1][..],
        ] {
            let encoded = base64_encode(case);
            assert_eq!(base64_decode(&encoded).unwrap(), case, "case {encoded}");
        }
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
        assert_eq!(base64_decode("Zm9vYmFy").unwrap(), b"foobar");
        assert!(base64_decode("Z m9v").is_err());
        assert!(base64_decode("Zm9").is_err());
    }

    #[test]
    fn a_password_hash_verifies_and_a_wrong_one_does_not() {
        let stored = hash_password("correct horse battery staple").unwrap();
        assert!(stored.starts_with("pbkdf2-sha256$"));
        assert!(verify_password("correct horse battery staple", &stored));
        assert!(!verify_password("Correct horse battery staple", &stored));
        assert!(!verify_password("", &stored));
        // A malformed or truncated record must be a clean failure, not a panic.
        assert!(!verify_password("x", ""));
        assert!(!verify_password("x", "pbkdf2-sha256$notanumber$aa$bb"));
        assert!(!verify_password("x", "md5$aa$bb"));
    }

    #[test]
    fn two_hashes_of_the_same_password_differ() {
        let a = hash_password("same").unwrap();
        let b = hash_password("same").unwrap();
        assert_ne!(a, b, "a fresh salt is used for every stored credential");
        assert!(verify_password("same", &a));
        assert!(verify_password("same", &b));
    }

    #[test]
    fn os_entropy_produces_varied_output() {
        let a = random_id(16);
        let b = random_id(16);
        assert_ne!(a, b);
        assert!(!a.contains('='));
        assert!(!a.contains('+'));
        assert!(!a.contains('/'));
    }

    #[test]
    fn constant_time_compare_is_length_aware() {
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(!constant_time_eq(b"abc", b"abd"));
        assert!(!constant_time_eq(b"abc", b"ab"));
    }
}
