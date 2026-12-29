//! The plane's one intake trust rule, [`TrustRule`]: the labels, authors and own logins of a
//! project's [`Trust`], its [`TrustPermission`], and the [`TrackerRoles`] its setters'
//! permissions are read from.
//!
//! [`IntakeTrust::eligible`] decides, with every setter's role given up front: the rule reads
//! the roles it needs first ([`TrustRule::roles_of`]) and then judges ([`TrustRule::judge`]),
//! so a synchronous judgement, such as the sweep's batch, takes roles read before it. A role is
//! looked up only when the author list is empty, the permission is not
//! [`TrustPermission::Off`] and the rule has a tracker to read on, and never for an own login.
//! A role that is unknown, or was not read, trusts no one.

use std::cell::Cell;
use std::collections::HashMap;

use mintswarm_config::{Eligibility, IntakeTrust, Trust, TrustPermission};
use mintswarm_domain::tracker::{LabelSetters, Login, RepoRole, SetBy};

use super::TrackerRoles;

/// The roles read of some logins, keyed by login in ASCII lower case: `None` for a role that is
/// unknown. A login it does not hold was not read, which judges as unknown.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Roles(HashMap<String, Option<RepoRole>>);

impl Roles {
    /// The role read of `login`, `None` when it is unknown or was not read.
    pub fn of(&self, login: &Login) -> Option<RepoRole> {
        self.0
            .get(&login.0.to_ascii_lowercase())
            .copied()
            .flatten()
    }

    /// Records `role` as the role of `login`.
    pub fn insert(&mut self, login: &Login, role: Option<RepoRole>) {
        self.0.insert(login.0.to_ascii_lowercase(), role);
    }

    /// Whether no role was read.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// What [`TrustRule::judge`] decided of an issue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Judgement {
    /// Whether the issue passes intake trust.
    pub eligibility: Eligibility,
    /// The role of the setter whose label made the issue eligible by the trust permission;
    /// `None` when an author or an own login made it eligible, and when it is not eligible.
    pub admitted_by: Option<RepoRole>,
}

/// A project's intake trust with the trust permission, and where its setters' roles are read.
#[derive(Debug, Clone)]
pub struct TrustRule {
    trust: Trust,
    permission: TrustPermission,
    roles: Option<TrackerRoles>,
}

impl Default for TrustRule {
    /// The rule of [`Trust::default`], which trusts no one.
    fn default() -> Self {
        Trust::default().into()
    }
}

impl From<Trust> for TrustRule {
    /// The rule of `trust` alone: the trust permission off, so no role is ever looked up.
    fn from(trust: Trust) -> Self {
        Self::new(trust, TrustPermission::Off, None)
    }
}

impl TrustRule {
    /// The rule of `trust` and `permission`, reading roles through `roles`, if any.
    pub fn new(trust: Trust, permission: TrustPermission, roles: Option<TrackerRoles>) -> Self {
        Self {
            trust,
            permission,
            roles,
        }
    }

    /// The labels, authors and own logins.
    pub fn trust(&self) -> &Trust {
        &self.trust
    }

    /// The trust permission.
    pub fn permission(&self) -> TrustPermission {
        self.permission
    }

    /// The trusted labels among `labels`, as [`Trust::carried`] gives them.
    pub fn carried(&self, labels: &[String]) -> Vec<String> {
        self.trust.carried(labels)
    }

    /// Whether the rule looks roles up: the author list is empty, the trust permission is not
    /// [`TrustPermission::Off`], and it has a tracker to read them on.
    pub fn looks_up(&self) -> bool {
        self.trust.authors.is_empty()
            && self.permission != TrustPermission::Off
            && self.roles.is_some()
    }

    /// The roles of `logins`, each read once, in ASCII lower case, own logins skipped; empty
    /// when the rule does not look roles up ([`TrustRule::looks_up`]).
    pub async fn roles_of<'a>(&self, logins: impl IntoIterator<Item = &'a Login>) -> Roles {
        let mut roles = Roles::default();
        let Some(source) = self.roles.as_ref().filter(|_| self.looks_up()) else {
            return roles;
        };
        for login in logins {
            let lower = login.0.to_ascii_lowercase();
            let own = self
                .trust
                .own
                .iter()
                .any(|own| own.0.eq_ignore_ascii_case(&lower));
            if own || roles.0.contains_key(&lower) {
                continue;
            }
            let role = source.role(login).await;
            roles.0.insert(lower, role);
        }
        roles
    }

    /// Whether an issue with `labels`, set by `setters`, passes intake trust, by
    /// [`IntakeTrust::eligible`] with the roles `roles` holds, and the role that admitted it.
    pub fn judge(&self, labels: &[String], setters: &LabelSetters, roles: &Roles) -> Judgement {
        let intake = IntakeTrust {
            labels: self.trust.labels.clone(),
            permission: self.permission,
            authors: self.trust.authors.clone(),
        };
        let admitted = Cell::new(None);
        let eligibility = intake.eligible(&self.trust.own, labels, setters, |login| {
            let role = roles.of(login);
            // `eligible` stops at the first trusted setter, so the last admitting role is its.
            if let Some(role) = role.filter(|role| self.permission.admits(*role)) {
                admitted.set(Some(role));
            }
            role
        });
        Judgement {
            eligibility,
            admitted_by: if eligibility == Eligibility::Trusted {
                admitted.get()
            } else {
                None
            },
        }
    }

    /// [`TrustRule::judge`] with the roles of the known setters of the carried labels read now.
    pub async fn judge_now(&self, labels: &[String], setters: &LabelSetters) -> Judgement {
        let roles = self.roles_of(&Self::setters_of(&self.carried(labels), setters)).await;
        self.judge(labels, setters, &roles)
    }

    /// The known setters of `labels`.
    pub fn setters_of(labels: &[String], setters: &LabelSetters) -> Vec<Login> {
        labels
            .iter()
            .filter_map(|label| match setters.get(label) {
                Some(SetBy::Known(setter)) => Some(setter.login.clone()),
                _ => None,
            })
            .collect()
    }
}
