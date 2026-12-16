//! Argon2id wrapping: the only place password material meets a hasher.
//!
//! Parameters are the argon2 crate's defaults (Argon2id, m = 19 MiB, t = 2,
//! p = 1) — the OWASP-recommended baseline. If a deployment needs stronger
//! parameters, they change here, deliberately, with a measurement; they do
//! not sprout as magic numbers at call sites.

use argon2::password_hash::{PasswordHasher, SaltString};
use argon2::{Argon2, PasswordHash as PhcString, PasswordVerifier};
use openroom_domain::user::PasswordHash;

pub fn hash_secret(secret: &str) -> Result<PasswordHash, String> {
    // 128-bit salt from the OS CSPRNG, b64-encoded by the PHC format.
    let mut salt_bytes = [0u8; 16];
    getrandom::fill(&mut salt_bytes).map_err(|e| format!("CSPRNG unavailable: {e}"))?;
    let salt = SaltString::encode_b64(&salt_bytes).map_err(|e| format!("salt encode: {e}"))?;
    let phc = Argon2::default()
        .hash_password(secret.as_bytes(), &salt)
        .map_err(|e| format!("argon2 hash failed: {e}"))?;
    Ok(PasswordHash::from_phc(phc.to_string()))
}

/// Constant-failure by construction: an unparseable stored hash is a data
/// error, reported as a failed verification (login refuses), never a panic.
pub fn verify_secret(secret: &str, stored: &PasswordHash) -> bool {
    let Ok(parsed) = PhcString::new(stored.phc()) else {
        tracing::error!("stored password hash is not valid PHC — account unusable");
        return false;
    };
    Argon2::default()
        .verify_password(secret.as_bytes(), &parsed)
        .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_reject() {
        let h = hash_secret("correct horse battery staple").unwrap();
        assert!(verify_secret("correct horse battery staple", &h));
        assert!(!verify_secret("Correct horse battery staple", &h));
        assert!(!verify_secret("", &h));
    }

    #[test]
    fn corrupted_hash_fails_closed() {
        let h = PasswordHash::from_phc("not-a-phc-string");
        assert!(!verify_secret("anything", &h));
    }
}
