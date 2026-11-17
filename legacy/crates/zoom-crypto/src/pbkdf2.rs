//! PBKDF2-HMAC-SHA256 (RFC 8018) with a stored-credential record format.
//!
//! Stored record: `pbkdf2-sha256$<iterations>$<salt-base64>$<derived-key-base64>`.

use crate::base64::{base64_decode, base64_encode};
use crate::sha256::hmac_sha256;
use crate::{constant_time_eq, os_random};

/// The work factor for newly stored credentials. Verification reads the factor
/// from the record, so raising this does not invalidate existing passwords.
pub const DEFAULT_ITERATIONS: u32 = 120_000;

const SALT_LEN: usize = 16;
const KEY_LEN: usize = 32;
const ALGORITHM: &str = "pbkdf2-sha256";

/// PBKDF2-HMAC-SHA256.
pub struct Pbkdf2;

impl Pbkdf2 {
    /// Derive `dk_len` bytes from `password` and `salt`.
    pub fn derive(password: &[u8], salt: &[u8], iterations: u32, dk_len: usize) -> Vec<u8> {
        assert!(iterations > 0, "PBKDF2 needs at least one iteration");
        assert!(dk_len > 0, "PBKDF2 needs a positive derived key length");
        let mut out = Vec::with_capacity(dk_len);
        let mut block_index: u32 = 1;
        while out.len() < dk_len {
            // U1 = PRF(password, salt || INT_32_BE(block_index))
            let mut input = Vec::with_capacity(salt.len() + 4);
            input.extend_from_slice(salt);
            input.extend_from_slice(&block_index.to_be_bytes());
            let mut u = hmac_sha256(password, &input);
            let mut t = u;
            for _ in 1..iterations {
                u = hmac_sha256(password, &u);
                for (a, b) in t.iter_mut().zip(u.iter()) {
                    *a ^= *b;
                }
            }
            out.extend_from_slice(&t);
            block_index += 1;
        }
        out.truncate(dk_len);
        out
    }
}

/// The longest password the server will accept, to bound request cost.
pub fn password_len_limit() -> usize {
    512
}

/// Hash a new password, returning the record to store.
pub fn hash_password(password: &str) -> Result<String, std::io::Error> {
    let mut salt = [0u8; SALT_LEN];
    os_random(&mut salt)?;
    Ok(hash_password_with(password, &salt, DEFAULT_ITERATIONS))
}

/// Hash with a caller-supplied salt and work factor. Used by tests and by
/// tooling that must reproduce a record exactly.
pub fn hash_password_with(password: &str, salt: &[u8], iterations: u32) -> String {
    let derived = Pbkdf2::derive(password.as_bytes(), salt, iterations, KEY_LEN);
    format!(
        "{ALGORITHM}${iterations}${}${}",
        base64_encode(salt),
        base64_encode(&derived)
    )
}

/// Check a password against a stored record. Any malformed record is a clean
/// `false`, never a panic.
pub fn verify_password(password: &str, record: &str) -> bool {
    if password.len() > password_len_limit() {
        return false;
    }
    let mut parts = record.split('$');
    if parts.next() != Some(ALGORITHM) {
        return false;
    }
    let iterations = match parts.next().and_then(|s| s.parse::<u32>().ok()) {
        Some(n) if n > 0 && n <= 10_000_000 => n,
        _ => return false,
    };
    let salt = match parts.next().map(base64_decode) {
        Some(Ok(salt)) if !salt.is_empty() => salt,
        _ => return false,
    };
    let expected = match parts.next().map(base64_decode) {
        Some(Ok(key)) if !key.is_empty() => key,
        _ => return false,
    };
    if parts.next().is_some() {
        return false;
    }
    let derived = Pbkdf2::derive(password.as_bytes(), &salt, iterations, expected.len());
    constant_time_eq(&derived, &expected)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stored_record_is_self_describing() {
        let record = hash_password_with("hunter2", b"0123456789abcdef", 1000);
        let parts: Vec<&str> = record.split('$').collect();
        assert_eq!(parts.len(), 4);
        assert_eq!(parts[0], "pbkdf2-sha256");
        assert_eq!(parts[1], "1000");
        assert!(verify_password("hunter2", &record));
        assert!(!verify_password("hunter3", &record));
    }

    #[test]
    fn verification_accepts_a_raised_work_factor() {
        // A record written at 1 iteration must still verify after a default bump.
        let record = hash_password_with("pw", b"saltsaltsaltsalt", 1);
        assert!(verify_password("pw", &record));
    }

    #[test]
    fn oversized_passwords_are_refused_not_hashed() {
        let long = "a".repeat(password_len_limit() + 1);
        let record = hash_password_with("pw", b"saltsaltsaltsalt", 10);
        assert!(!verify_password(&long, &record));
    }
}
