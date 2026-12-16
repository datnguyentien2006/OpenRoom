//! Accounts and sessions: who may log in, and with what proof.
//!
//! Account persistence is a trait here so the service is testable without a
//! filesystem; the file-backed implementation (`JsonAccountStore`) is what
//! openroomd wires in Phase 1. A SQL store replaces it behind the same trait —
//! recorded as the Phase-2 upgrade path, not built ahead of need.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use openroom_domain::session::{Session, SessionToken};
use openroom_domain::user::{Account, DisplayName, UserId};

use crate::crypto;

// --- storage ----------------------------------------------------------------

#[derive(Debug, PartialEq, Eq)]
pub enum StoreError {
    Io(String),
    Encoding(String),
}

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(e) => write!(f, "account store I/O: {e}"),
            Self::Encoding(e) => write!(f, "account store encoding: {e}"),
        }
    }
}

impl std::error::Error for StoreError {}

/// Account persistence. Implementations must treat `save` as upsert and be
/// safe to call from multiple threads.
pub trait AccountStore: Send + Sync {
    fn save(&self, account: Account) -> Result<(), StoreError>;
    fn get(&self, id: &UserId) -> Result<Option<Account>, StoreError>;
}

/// In-memory store: tests, and `--dev-ephemeral` style deployments.
pub struct MemoryAccountStore {
    accounts: Mutex<HashMap<UserId, Account>>,
}

impl MemoryAccountStore {
    pub fn new() -> Self {
        Self {
            accounts: Mutex::new(HashMap::new()),
        }
    }
}

impl Default for MemoryAccountStore {
    fn default() -> Self {
        Self::new()
    }
}

impl AccountStore for MemoryAccountStore {
    fn save(&self, account: Account) -> Result<(), StoreError> {
        self.accounts
            .lock()
            .unwrap()
            .insert(account.id.clone(), account);
        Ok(())
    }

    fn get(&self, id: &UserId) -> Result<Option<Account>, StoreError> {
        Ok(self.accounts.lock().unwrap().get(id).cloned())
    }
}

// The file format: a JSON array of account records. Serde lives here with the
// file format only — the domain types carry no serialization traits.
mod file_format {
    use openroom_domain::user::{Account, DisplayName, PasswordHash, UserId};
    use serde::{Deserialize, Serialize};

    #[derive(Serialize, Deserialize)]
    pub struct AccountRecord {
        pub id: String,
        pub name: String,
        /// Argon2 PHC string.
        pub password_phc: String,
    }

    #[derive(Serialize, Deserialize)]
    #[serde(transparent)]
    pub struct AccountList(pub Vec<AccountRecord>);

    pub fn to_json(accounts: &[Account]) -> Result<Vec<u8>, serde_json::Error> {
        let list = AccountList(
            accounts
                .iter()
                .map(|a| AccountRecord {
                    id: a.id.as_str().to_string(),
                    name: a.name.as_str().to_string(),
                    password_phc: a.password.phc().to_string(),
                })
                .collect(),
        );
        serde_json::to_vec_pretty(&list)
    }

    pub fn from_json(data: &[u8]) -> Result<Vec<Account>, serde_json::Error> {
        let list: AccountList = serde_json::from_slice(data)?;
        Ok(list
            .0
            .into_iter()
            .map(|r| Account {
                id: UserId::new(r.id),
                // A stored name that no longer passes the domain check (e.g.
                // edited config, older rules) degrades to a neutral name
                // rather than failing the whole store load.
                name: DisplayName::new(r.name)
                    .unwrap_or_else(|_| DisplayName::new("user").expect("constant is valid")),
                password: PasswordHash::from_phc(r.password_phc),
            })
            .collect())
    }
}

/// JSON file store with atomic writes (write temp, rename over). The file is
/// the deployment's account list; its location and permissions are a
/// configuration concern of openroomd, not this crate.
pub struct JsonAccountStore {
    path: std::path::PathBuf,
    accounts: Mutex<HashMap<UserId, Account>>,
}

impl JsonAccountStore {
    pub fn load(path: impl Into<std::path::PathBuf>) -> Result<Self, StoreError> {
        let path = path.into();
        let accounts = match std::fs::read(&path) {
            Ok(data) => file_format::from_json(&data)
                .map_err(|e| StoreError::Encoding(e.to_string()))?
                .into_iter()
                .map(|a| (a.id.clone(), a))
                .collect(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => HashMap::new(),
            Err(e) => return Err(StoreError::Io(e.to_string())),
        };
        Ok(Self {
            path,
            accounts: Mutex::new(accounts),
        })
    }
}

impl AccountStore for JsonAccountStore {
    fn save(&self, account: Account) -> Result<(), StoreError> {
        let mut accounts = self.accounts.lock().unwrap();
        accounts.insert(account.id.clone(), account);
        let list: Vec<Account> = accounts.values().cloned().collect();
        let data = file_format::to_json(&list).map_err(|e| StoreError::Encoding(e.to_string()))?;
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, data).map_err(|e| StoreError::Io(e.to_string()))?;
        std::fs::rename(&tmp, &self.path).map_err(|e| StoreError::Io(e.to_string()))?;
        Ok(())
    }

    fn get(&self, id: &UserId) -> Result<Option<Account>, StoreError> {
        Ok(self.accounts.lock().unwrap().get(id).cloned())
    }
}

// --- service ----------------------------------------------------------------

/// Authentication policy from deployment configuration. No `Default`: a
/// deployment that forgets a value gets a construction error, not a number
/// someone picked in code.
#[derive(Clone, Debug)]
pub struct AuthConfig {
    /// Session lifetime. Login sessions expire; there is no refresh in
    /// Phase 1 (re-login is the refresh).
    pub session_ttl: Duration,
    pub password_min_len: usize,
    pub password_max_len: usize,
    /// User ids are `[a-z0-9._-]` within these bounds.
    pub user_id_min_len: usize,
    pub user_id_max_len: usize,
}

#[derive(Debug, PartialEq, Eq)]
pub enum AuthError {
    BadUserId(&'static str),
    BadPassword(&'static str),
    BadDisplayName(openroom_domain::user::InvalidName),
    UserExists,
    /// Wrong password or unknown user — deliberately one error, so a login
    /// attempt reveals neither.
    LoginRefused,
    /// Argon2 hashing itself failed (resource exhaustion, bad params).
    Hash(String),
    Store(StoreError),
}

impl std::fmt::Display for AuthError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BadUserId(why) => write!(f, "user id: {why}"),
            Self::BadPassword(why) => write!(f, "password: {why}"),
            Self::BadDisplayName(e) => write!(f, "display name: {e}"),
            Self::UserExists => f.write_str("user already exists"),
            Self::LoginRefused => f.write_str("login refused"),
            Self::Hash(e) => write!(f, "password hashing: {e}"),
            Self::Store(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for AuthError {}

impl From<StoreError> for AuthError {
    fn from(e: StoreError) -> Self {
        Self::Store(e)
    }
}

pub struct AuthService {
    accounts: Arc<dyn AccountStore>,
    sessions: Mutex<HashMap<String, Session>>,
    cfg: AuthConfig,
}

impl AuthService {
    pub fn new(accounts: impl AccountStore + 'static, cfg: AuthConfig) -> Self {
        Self {
            accounts: Arc::new(accounts),
            sessions: Mutex::new(HashMap::new()),
            cfg,
        }
    }

    pub fn config(&self) -> &AuthConfig {
        &self.cfg
    }

    /// Fetch an account record (profile lookups; never exposes the hash
    /// through the API — `Account`'s hash field is redacted by the domain).
    pub fn account(&self, id: &UserId) -> Result<Option<Account>, StoreError> {
        self.accounts.get(id)
    }

    // -- accounts -----------------------------------------------------------

    /// Create an account and, in the same step, a logged-in session — the
    /// only path that ends registered *and* authenticated without a second
    /// request.
    pub fn register(
        &self,
        user_id: &str,
        display_name: &str,
        password: &str,
        now: SystemTime,
    ) -> Result<Session, AuthError> {
        self.check_user_id(user_id)?;
        self.check_password(password)?;
        let name = DisplayName::new(display_name).map_err(AuthError::BadDisplayName)?;

        let id = UserId::new(user_id);
        if self.accounts.get(&id)?.is_some() {
            return Err(AuthError::UserExists);
        }
        let hash = crypto::hash_secret(password).map_err(AuthError::Hash)?;
        let account = Account {
            id: id.clone(),
            name,
            password: hash,
        };
        self.accounts.save(account)?;

        Ok(self.issue_session(id, now))
    }

    /// Verify a login and mint a session.
    pub fn login(
        &self,
        user_id: &str,
        password: &str,
        now: SystemTime,
    ) -> Result<Session, AuthError> {
        self.check_password(password)?; // cheap rejection before hashing
        let id = UserId::new(user_id);
        let Some(account) = self.accounts.get(&id)? else {
            // Same shape and cost as a failed verify, to keep "unknown user"
            // and "wrong password" indistinguishable from the outside.
            let _ = crypto::hash_secret(password);
            return Err(AuthError::LoginRefused);
        };
        if !crypto::verify_secret(password, &account.password) {
            return Err(AuthError::LoginRefused);
        }
        Ok(self.issue_session(id, now))
    }

    // -- sessions -----------------------------------------------------------

    fn issue_session(&self, user: UserId, now: SystemTime) -> Session {
        let token = SessionToken::from_random(new_token_hex());
        let session = Session::new(token, user, now, self.cfg.session_ttl);
        self.sessions
            .lock()
            .unwrap()
            .insert(session.token.as_str().to_string(), session.clone());
        session
    }

    /// The authenticated user for a presented token, `None` if unknown or
    /// expired. Expired sessions are dropped on sight.
    pub fn resolve(&self, token: &str, now: SystemTime) -> Option<Session> {
        let mut sessions = self.sessions.lock().unwrap();
        let session = sessions.get(token)?;
        if session.expired(now) {
            sessions.remove(token);
            return None;
        }
        Some(session.clone())
    }

    pub fn logout(&self, token: &str) {
        self.sessions.lock().unwrap().remove(token);
    }

    /// Count of live sessions (a metric, and a sweep assertion in tests).
    pub fn live_sessions(&self, now: SystemTime) -> usize {
        let mut sessions = self.sessions.lock().unwrap();
        sessions.retain(|_, s| !s.expired(now));
        sessions.len()
    }

    fn check_user_id(&self, user_id: &str) -> Result<(), AuthError> {
        if user_id.len() < self.cfg.user_id_min_len {
            return Err(AuthError::BadUserId("too short"));
        }
        if user_id.len() > self.cfg.user_id_max_len {
            return Err(AuthError::BadUserId("too long"));
        }
        if !user_id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-'))
        {
            return Err(AuthError::BadUserId("allowed: a-z 0-9 . _ -"));
        }
        Ok(())
    }

    fn check_password(&self, password: &str) -> Result<(), AuthError> {
        if password.chars().count() < self.cfg.password_min_len {
            return Err(AuthError::BadPassword("too short"));
        }
        if password.chars().count() > self.cfg.password_max_len {
            return Err(AuthError::BadPassword("too long"));
        }
        Ok(())
    }
}

/// 256 bits from the OS CSPRNG, hex-encoded. The token a browser holds.
fn new_token_hex() -> String {
    use std::fmt::Write;
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).expect("OS CSPRNG unavailable — cannot issue sessions");
    let mut s = String::with_capacity(64);
    for b in bytes {
        let _ = write!(s, "{b:02x}");
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> AuthConfig {
        AuthConfig {
            session_ttl: Duration::from_secs(3600),
            password_min_len: 8,
            password_max_len: 256,
            user_id_min_len: 3,
            user_id_max_len: 32,
        }
    }

    fn t(secs: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000 + secs)
    }

    #[test]
    fn register_then_login_issue_distinct_sessions() {
        let svc = AuthService::new(MemoryAccountStore::new(), cfg());
        let s1 = svc.register("alice", "Alice", "password123", t(0)).unwrap();
        let s2 = svc.login("alice", "password123", t(1)).unwrap();
        assert_ne!(s1.token.as_str(), s2.token.as_str());
        assert_eq!(s1.user.as_str(), "alice");
        // Both live.
        assert!(svc.resolve(s1.token.as_str(), t(2)).is_some());
        assert!(svc.resolve(s2.token.as_str(), t(2)).is_some());
    }

    #[test]
    fn login_refusal_is_indistinguishable_for_unknown_user_and_wrong_password() {
        let svc = AuthService::new(MemoryAccountStore::new(), cfg());
        svc.register("alice", "Alice", "password123", t(0)).unwrap();
        assert!(matches!(
            svc.login("nobody", "password123", t(1)),
            Err(AuthError::LoginRefused)
        ));
        assert!(matches!(
            svc.login("alice", "wrongpass1", t(1)),
            Err(AuthError::LoginRefused)
        ));
    }

    #[test]
    fn sessions_expire_and_are_swept() {
        let svc = AuthService::new(MemoryAccountStore::new(), cfg());
        let s = svc.login("x", "password123", t(0));
        assert!(s.is_err(), "no account yet");
        svc.register("bob", "Bob", "password123", t(0)).unwrap();
        let s = svc.login("bob", "password123", t(1)).unwrap();
        assert!(svc.resolve(s.token.as_str(), t(3600)).is_some());
        // Boundary: expired at ttl, like the domain rule says.
        assert!(svc.resolve(s.token.as_str(), t(3601)).is_none());
        assert_eq!(svc.live_sessions(t(3601)), 0);
    }

    #[test]
    fn registration_policy_comes_from_config() {
        let strict = AuthConfig {
            session_ttl: Duration::from_secs(60),
            password_min_len: 20,
            password_max_len: 256,
            user_id_min_len: 3,
            user_id_max_len: 32,
        };
        let svc = AuthService::new(MemoryAccountStore::new(), strict);
        assert!(matches!(
            svc.register("carol", "Carol", "short", t(0)),
            Err(AuthError::BadPassword("too short"))
        ));
        // The same code accepts a longer password: the limit is data.
        assert!(
            svc.register("carol", "Carol", "01234567890123456789", t(0))
                .is_ok()
        );
    }

    #[test]
    fn user_id_charset_is_enforced() {
        let svc = AuthService::new(MemoryAccountStore::new(), cfg());
        assert!(
            svc.register("ab", "x", "password123", t(0)).is_err(),
            "too short"
        );
        assert!(
            svc.register("Bad Name", "x", "password123", t(0)).is_err(),
            "charset"
        );
        assert!(svc.register("ok.name-1", "x", "password123", t(0)).is_ok());
    }

    #[test]
    fn file_store_roundtrips_and_is_an_upsert() {
        let dir = std::env::temp_dir().join(format!("openroom-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("users.json");
        let _ = std::fs::remove_file(&path);

        let store = JsonAccountStore::load(&path).unwrap();
        let svc = AuthService::new(store, cfg());
        svc.register("dave", "Dave", "password123", t(0)).unwrap();
        // Register again over a *fresh* service pointed at the same file: the
        // account must exist (persistence), so the second register must see
        // UserExists and the login must work.
        let store2 = JsonAccountStore::load(&path).unwrap();
        let svc2 = AuthService::new(store2, cfg());
        assert!(matches!(
            svc2.register("dave", "Dave2", "password456", t(1)),
            Err(AuthError::UserExists)
        ));
        assert!(svc2.login("dave", "password123", t(2)).is_ok());

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn logout_kills_the_session() {
        let svc = AuthService::new(MemoryAccountStore::new(), cfg());
        let s = svc.register("erin", "Erin", "password123", t(0)).unwrap();
        assert!(svc.resolve(s.token.as_str(), t(0)).is_some());
        svc.logout(s.token.as_str());
        assert!(svc.resolve(s.token.as_str(), t(0)).is_none());
    }
}
