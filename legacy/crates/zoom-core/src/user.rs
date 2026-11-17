//! Accounts.
//!
//! A user owns a *personal meeting number*  -  the reusable id the client shows on
//! the home screen  -  as distinct from the per-meeting numbers the scheduler
//! hands out. Credentials are stored as an opaque PBKDF2 record produced by
//! `zoom-crypto`; this module never sees a plaintext password after hashing.

use zoom_json::Json;

use crate::error::CoreError;
use crate::id::{validate_display_name, validate_email, MeetingNumber, UserId};

/// What a user may do on the account.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// Full control, including deleting the account.
    Owner,
    /// May administer other members.
    Admin,
    /// An ordinary licensed user.
    Member,
    /// A user who exists only for one meeting (external participant login).
    Guest,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Role::Owner => "owner",
            Role::Admin => "admin",
            Role::Member => "member",
            Role::Guest => "guest",
        }
    }

    pub fn parse(text: &str) -> Result<Role, CoreError> {
        match text {
            "owner" => Ok(Role::Owner),
            "admin" => Ok(Role::Admin),
            "member" => Ok(Role::Member),
            "guest" => Ok(Role::Guest),
            other => Err(CoreError::invalid(format!("unknown role `{other}`"))),
        }
    }

    /// Whether this role may administer other members and account settings.
    pub fn is_admin(self) -> bool {
        matches!(self, Role::Owner | Role::Admin)
    }
}

/// A registered account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct User {
    pub id: UserId,
    /// Normalised (lower-cased) email address; unique across the account.
    pub email: String,
    pub display_name: String,
    /// The PBKDF2 record, opaque to this layer.
    pub password_hash: String,
    pub personal_meeting_number: MeetingNumber,
    pub role: Role,
    pub created_at: i64,
    /// A disabled account authenticates but may do nothing.
    pub active: bool,
}

impl User {
    /// Create a user, validating every free-form field.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: UserId,
        email: &str,
        display_name: &str,
        password_hash: String,
        personal_meeting_number: MeetingNumber,
        role: Role,
        created_at: i64,
    ) -> Result<User, CoreError> {
        Ok(User {
            id,
            email: validate_email(email)?,
            display_name: validate_display_name(display_name)?,
            password_hash,
            personal_meeting_number,
            role,
            created_at,
            active: true,
        })
    }

    /// Apply a profile update. `None` fields are left unchanged.
    pub fn update_profile(
        &mut self,
        display_name: Option<&str>,
        email: Option<&str>,
    ) -> Result<(), CoreError> {
        if let Some(name) = display_name {
            self.display_name = validate_display_name(name)?;
        }
        if let Some(mail) = email {
            self.email = validate_email(mail)?;
        }
        Ok(())
    }

    pub fn to_json(&self) -> Json {
        Json::object([
            ("id", self.id.to_json()),
            ("email", Json::string(&self.email)),
            ("display_name", Json::string(&self.display_name)),
            ("password_hash", Json::string(&self.password_hash)),
            ("personal_meeting_number", self.personal_meeting_number.to_json()),
            ("role", Json::string(self.role.as_str())),
            ("created_at", Json::Int(self.created_at)),
            ("active", Json::Bool(self.active)),
        ])
    }

    pub fn from_json(value: &Json) -> Result<User, CoreError> {
        Ok(User {
            id: UserId::from_json(value.field("id")?)?,
            email: validate_email(value.str_field("email")?)?,
            display_name: validate_display_name(value.str_field("display_name")?)?,
            password_hash: value.str_field("password_hash")?.to_string(),
            personal_meeting_number: MeetingNumber::from_json(
                value.field("personal_meeting_number")?,
            )?,
            role: Role::parse(value.str_field("role")?)?,
            created_at: value.i64_field("created_at")?,
            active: value.bool_field("active")?,
        })
    }

    /// The public projection: everything a peer may see, no credential material.
    pub fn to_public_json(&self) -> Json {
        self.to_public().to_json()
    }

    /// The public projection as a typed value.
    pub fn to_public(&self) -> PublicUser {
        PublicUser {
            id: self.id.clone(),
            display_name: self.display_name.clone(),
            personal_meeting_number: self.personal_meeting_number,
            role: self.role,
        }
    }
}

/// What one user may see about another: identity and meeting number, but never
/// an email address or a credential.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicUser {
    pub id: UserId,
    pub display_name: String,
    pub personal_meeting_number: MeetingNumber,
    pub role: Role,
}

impl PublicUser {
    pub fn to_json(&self) -> Json {
        Json::object([
            ("id", self.id.to_json()),
            ("display_name", Json::string(&self.display_name)),
            (
                "personal_meeting_number",
                self.personal_meeting_number.to_json(),
            ),
            ("role", Json::string(self.role.as_str())),
        ])
    }

    pub fn from_json(value: &Json) -> Result<PublicUser, CoreError> {
        Ok(PublicUser {
            id: UserId::from_json(value.field("id")?)?,
            display_name: validate_display_name(value.str_field("display_name")?)?,
            personal_meeting_number: MeetingNumber::from_json(
                value.field("personal_meeting_number")?,
            )?,
            role: Role::parse(value.str_field("role")?)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> User {
        User::new(
            UserId::parse("u1").unwrap(),
            "Ann@Example.com",
            "Ann",
            "pbkdf2-sha256$1$aa$bb".into(),
            MeetingNumber::new(123_456_789).unwrap(),
            Role::Member,
            1_000,
        )
        .unwrap()
    }

    #[test]
    fn construction_normalises_and_validates() {
        let u = sample();
        assert_eq!(u.email, "ann@example.com");
        assert_eq!(u.display_name, "Ann");
        assert!(u.active);
        assert!(User::new(
            UserId::parse("u2").unwrap(),
            "bad-email",
            "X",
            "h".into(),
            MeetingNumber::new(123_456_789).unwrap(),
            Role::Member,
            0
        )
        .is_err());
    }

    #[test]
    fn profile_updates_only_touch_given_fields() {
        let mut u = sample();
        u.update_profile(Some("  Ann B  "), None).unwrap();
        assert_eq!(u.display_name, "Ann B");
        assert_eq!(u.email, "ann@example.com");
        u.update_profile(None, Some("a@b.com")).unwrap();
        assert_eq!(u.email, "a@b.com");
        assert!(u.update_profile(Some("   "), None).is_err());
    }

    #[test]
    fn json_round_trips_and_public_view_hides_the_hash() {
        let u = sample();
        let back = User::from_json(&u.to_json()).unwrap();
        assert_eq!(back, u);
        let public = u.to_public_json().to_string();
        assert!(!public.contains("password"));
        assert!(!public.contains("pbkdf2"));
        assert!(public.contains("Ann"));
    }

    #[test]
    fn roles_parse_and_classify() {
        assert_eq!(Role::parse("admin").unwrap(), Role::Admin);
        assert!(Role::Admin.is_admin());
        assert!(!Role::Guest.is_admin());
        assert!(Role::parse("root").is_err());
    }
}
