//! The Control API's identity and its OpenAPI document: the `mintswarm.control.v1` services
//! of the embedded descriptors, as `mintswarm-server check --openapi` writes and checks it.

use mintswarm_transcode::ApiInfo;

/// The proto package the Control API serves.
pub const PACKAGE: &str = "mintswarm.control.v1";
/// The Control API's title.
pub const TITLE: &str = "mintswarm Control API";
/// The Control API's version.
pub const VERSION: &str = "1";
/// The file name of the committed OpenAPI document.
pub const OPENAPI_FILE: &str = "mintswarm.control.v1.openapi.json";

/// Why the Control API's document cannot be built.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The embedded descriptors do not decode.
    #[error("the descriptors are unusable: {0}")]
    Descriptors(String),
    /// The descriptors hold no service of [`PACKAGE`].
    #[error("the descriptors hold no {PACKAGE} service")]
    NoServices,
    /// The transcoding layer refuses the selection or the identity.
    #[error(transparent)]
    Transcode(#[from] mintswarm_transcode::Error),
}

/// The Control API's identity: [`TITLE`] at [`VERSION`].
pub fn info() -> ApiInfo {
    ApiInfo::new(TITLE, VERSION)
}

/// The full names of the embedded descriptors' services in [`PACKAGE`], in their order.
///
/// # Errors
///
/// [`Error::Descriptors`] when the descriptors do not decode, and [`Error::NoServices`] when
/// none is in [`PACKAGE`], since an empty selection would mean every annotated RPC.
pub fn services() -> Result<Vec<String>, Error> {
    let pool = mintswarm_proto::descriptor_pool().map_err(Error::Descriptors)?;
    let services: Vec<String> = pool
        .services()
        .filter(|service| service.package_name() == PACKAGE)
        .map(|service| service.full_name().to_owned())
        .collect();
    if services.is_empty() {
        return Err(Error::NoServices);
    }
    Ok(services)
}

/// The OpenAPI document of [`services`], as pretty-printed JSON ending in one newline.
///
/// # Errors
///
/// See [`Error`].
pub fn openapi_document() -> Result<String, Error> {
    let pool = mintswarm_proto::descriptor_pool().map_err(Error::Descriptors)?;
    let document = mintswarm_transcode::openapi(pool, &info(), &services()?)?;
    Ok(format!("{document:#}\n"))
}
