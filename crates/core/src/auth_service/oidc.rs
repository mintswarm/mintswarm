//! The oidc login provider (design #634, §6): a person signs in at an OpenID Connect issuer and
//! is admitted by the provider's claim rule. Its client of the issuer is in `oidc/issuer.rs`
//! ([`Issuer`]).

mod issuer;

pub use issuer::{
    ClientSecret, DeviceAnswer, DeviceGrant, Issuer, IssuerHttp, IssuerHttpError, Metadata,
};
