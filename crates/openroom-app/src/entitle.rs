//! Entitlement enforcement: resolve a user to their plan's limits.
//!
//! The table and grants both come from deployment configuration (openroomd). The
//! service is the single place that answers "what may this user do"; callers
//! pass the resulting [`Limits`] into the domain rules. No limit value exists
//! in this crate.

use std::collections::HashMap;
use std::sync::Mutex;

use openroom_domain::entitle::{Entitlements, Limits, Plan, PlanId};
use openroom_domain::user::UserId;

#[derive(Debug, PartialEq, Eq)]
pub enum EntitleError {
    /// A configured grant names a plan the table does not define.
    UnknownGrant { user: String, plan: String },
}

impl std::fmt::Display for EntitleError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownGrant { user, plan } => {
                write!(f, "user {user} is granted unknown plan {plan}")
            }
        }
    }
}

impl std::error::Error for EntitleError {}

pub struct EntitlementService {
    table: Entitlements,
    grants: Mutex<HashMap<UserId, PlanId>>,
}

impl EntitlementService {
    /// `grants` maps user id → plan id; every entry must name a defined plan.
    pub fn new(table: Entitlements, grants: HashMap<String, String>) -> Result<Self, EntitleError> {
        // Validate at construction: a broken grant is a configuration error
        // that must fail the deployment, not a user's request at runtime.
        let grants = grants
            .into_iter()
            .map(|(user, plan)| {
                let plan_id = PlanId::new(plan.clone());
                if table.plan(&plan_id).is_none() {
                    return Err(EntitleError::UnknownGrant { user, plan });
                }
                Ok((UserId::new(user), plan_id))
            })
            .collect::<Result<HashMap<_, _>, EntitleError>>()?;
        Ok(Self {
            table,
            grants: Mutex::new(grants),
        })
    }

    /// The limits that apply to this user right now: their granted plan, or
    /// the deployment's default plan.
    pub fn limits_for(&self, user: &UserId) -> Limits {
        self.plan_for(user).limits
    }

    pub fn plan_for(&self, user: &UserId) -> Plan {
        match self.grants.lock().unwrap().get(user) {
            Some(id) => self
                .table
                .plan(id)
                .expect("grants validated at construction")
                .clone(),
            None => self.table.default_plan().clone(),
        }
    }

    pub fn default_plan(&self) -> Plan {
        self.table.default_plan().clone()
    }

    /// Grant a plan to a user (admin surface, later phases; used by tests to
    /// prove the add-on path).
    pub fn grant(&self, user: UserId, plan: PlanId) -> Result<(), EntitleError> {
        if self.table.plan(&plan).is_none() {
            return Err(EntitleError::UnknownGrant {
                user: user.as_str().to_string(),
                plan: plan.0,
            });
        }
        self.grants.lock().unwrap().insert(user, plan);
        Ok(())
    }

    pub fn plan_table(&self) -> &Entitlements {
        &self.table
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openroom_domain::entitle::{Limits, Plan};
    use openroom_domain::user::UserId;

    fn table() -> Entitlements {
        Entitlements::new(
            vec![
                Plan {
                    id: PlanId::new("free"),
                    limits: Limits {
                        max_room_participants: 100,
                        max_live_rooms_per_user: 3,
                        max_meeting_duration: None,
                    },
                },
                Plan {
                    id: PlanId::new("dev-two"),
                    limits: Limits {
                        max_room_participants: 2,
                        max_live_rooms_per_user: 1,
                        max_meeting_duration: None,
                    },
                },
            ],
            PlanId::new("free"),
        )
        .unwrap()
    }

    #[test]
    fn default_plan_applies_without_grant() {
        let svc = EntitlementService::new(table(), HashMap::new()).unwrap();
        assert_eq!(
            svc.limits_for(&UserId::new("anyone")).max_room_participants,
            100
        );
    }

    #[test]
    fn grants_apply_and_unknown_grants_fail_the_deployment() {
        let mut grants = HashMap::new();
        grants.insert("big-room-al".to_string(), "dev-two".to_string());
        let svc = EntitlementService::new(table(), grants).unwrap();
        assert_eq!(
            svc.limits_for(&UserId::new("big-room-al"))
                .max_room_participants,
            2
        );
        assert_eq!(
            svc.limits_for(&UserId::new("someone-else"))
                .max_room_participants,
            100
        );

        let mut bad = HashMap::new();
        bad.insert("u".to_string(), "no-such-plan".to_string());
        assert!(matches!(
            EntitlementService::new(table(), bad),
            Err(EntitleError::UnknownGrant { .. })
        ));
    }

    #[test]
    fn the_add_on_path_is_the_same_service() {
        // The brief's entitlement test: without the add-on the 101st is
        // refused, with it admitted — same rule, different configured cap.
        let svc = EntitlementService::new(table(), HashMap::new()).unwrap();
        let host = UserId::new("host");
        assert_eq!(svc.limits_for(&host).max_room_participants, 100);
        svc.grant(host.clone(), PlanId::new("dev-two")).unwrap();
        assert_eq!(svc.limits_for(&host).max_room_participants, 2);
    }
}
