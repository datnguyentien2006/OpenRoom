//! Entitlements: what a plan allows.
//!
//! The rule that drives this module's shape: **no limit may exist as a number
//! in code.** Every cap is a field of [`Limits`], produced from deployment
//! configuration and handed to the rule that needs it. A reviewer can grep
//! this crate for literals and find none that decide product capacity.

use std::collections::BTreeMap;

/// The caps one plan grants. A field added here must be wired from config in
/// openroomd, or it is a bug — there is deliberately no `Default`, because a
/// default is a hardcoded number waiting to be forgotten.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Maximum participants in one room, host included.
    pub max_room_participants: u32,
    /// How many rooms a single user may have live at once.
    pub max_live_rooms_per_user: u32,
    /// Maximum meeting duration. `None` = no server-enforced cap, which is what
    /// the shipped default plan grants (a meeting with no time limit). A plan
    /// with a duration gets a deadline fixed at creation and enforced by the
    /// server clock (ADR-0016).
    pub max_meeting_duration: Option<std::time::Duration>,
}

/// A named plan: id + its limits.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    pub id: PlanId,
    pub limits: Limits,
}

/// Plan identifier (`"free"`, `"large-meeting-300"`, ...). Configuration
/// defines the ids; the domain only compares them.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct PlanId(pub String);

impl PlanId {
    pub fn new(s: impl Into<String>) -> Self {
        Self(s.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The entitlement table: the plans that exist and which one a user gets by
/// default. Built from configuration; nothing here invents numbers.
#[derive(Clone, Debug)]
pub struct Entitlements {
    plans: BTreeMap<PlanId, Plan>,
    default_plan: PlanId,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EntitleError {
    UnknownPlan(String),
}

impl std::fmt::Display for EntitleError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownPlan(id) => write!(f, "unknown plan id: {id}"),
        }
    }
}

impl std::error::Error for EntitleError {}

impl Entitlements {
    /// `default_plan` must exist in `plans` — a default pointing at nothing is
    /// a configuration error, not a runtime surprise.
    pub fn new(plans: Vec<Plan>, default_plan: PlanId) -> Result<Self, EntitleError> {
        if !plans.iter().any(|p| p.id == default_plan) {
            return Err(EntitleError::UnknownPlan(default_plan.0));
        }
        Ok(Self {
            plans: plans.into_iter().map(|p| (p.id.clone(), p)).collect(),
            default_plan,
        })
    }

    pub fn plan(&self, id: &PlanId) -> Option<&Plan> {
        self.plans.get(id)
    }

    /// The plan a user with no explicit grant gets.
    pub fn default_plan(&self) -> &Plan {
        // Construction guarantees the id exists; unwrap is a documented
        // invariant, not a guess.
        self.plans
            .get(&self.default_plan)
            .expect("default plan exists by construction")
    }

    pub fn default_plan_id(&self) -> &PlanId {
        &self.default_plan
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plans() -> Vec<Plan> {
        vec![
            Plan {
                id: PlanId::new("dev-two"),
                limits: Limits {
                    max_room_participants: 2,
                    max_live_rooms_per_user: 1,
                    max_meeting_duration: None,
                },
            },
            Plan {
                id: PlanId::new("free"),
                limits: Limits {
                    max_room_participants: 100,
                    max_live_rooms_per_user: 3,
                    max_meeting_duration: Some(std::time::Duration::from_secs(30 * 3600)),
                },
            },
            Plan {
                id: PlanId::new("large-500"),
                limits: Limits {
                    max_room_participants: 500,
                    max_live_rooms_per_user: 3,
                    max_meeting_duration: Some(std::time::Duration::from_secs(30 * 3600)),
                },
            },
        ]
    }

    #[test]
    fn default_plan_must_exist() {
        assert!(Entitlements::new(plans(), PlanId::new("nope")).is_err());
        assert!(Entitlements::new(plans(), PlanId::new("dev-two")).is_ok());
    }

    #[test]
    fn limits_come_from_config_not_code() {
        // The same binary serves a 2-person dev plan and a 500-seat plan; the
        // rule is one, the numbers are data.
        let e = Entitlements::new(plans(), PlanId::new("dev-two")).unwrap();
        assert_eq!(e.default_plan().limits.max_room_participants, 2);
        let e = Entitlements::new(plans(), PlanId::new("large-500")).unwrap();
        assert_eq!(e.default_plan().limits.max_room_participants, 500);
    }
}
