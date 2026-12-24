//! [`Tenancy`], which tenant a project belongs to. A self-hosted or local installation, hosted or
//! not, is single-tenant and multi-user, so [`SingleTenant`] gives its one tenant for every
//! project; only the multi-tenant SaaS has more than one.

use mintswarm_domain::ids::ProjectId;

/// A tenant of the control plane: the owner of a set of projects whose data never mixes with
/// another tenant's.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TenantId(pub String);

/// Which tenant a project belongs to.
pub trait Tenancy: Send + Sync {
    /// The tenant `project` belongs to.
    fn tenant_of(&self, project: &ProjectId) -> TenantId;
}

/// The tenancy of a single-tenant installation: one tenant, for every project.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SingleTenant {
    tenant: TenantId,
}

impl SingleTenant {
    /// The id of a single-tenant installation's one tenant.
    pub const TENANT: &str = "default";

    /// The tenancy whose one tenant is [`SingleTenant::TENANT`].
    pub fn new() -> Self {
        Self {
            tenant: TenantId(Self::TENANT.to_owned()),
        }
    }
}

impl Default for SingleTenant {
    fn default() -> Self {
        Self::new()
    }
}

impl Tenancy for SingleTenant {
    fn tenant_of(&self, _project: &ProjectId) -> TenantId {
        self.tenant.clone()
    }
}
