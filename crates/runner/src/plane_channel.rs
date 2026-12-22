//! The channel to the plane (design §9.3): a tonic [`Channel`] over a connector of its own, which
//! speaks TLS 1.3, with 1.2 accepted, through rustls with the ring provider and ALPN `h2`, or plain
//! HTTP/2 to a loopback host only.
//!
//! [`connect`] connects at once, so the TLS handshake, and the certificate checks in it, finish
//! before the caller can send any RPC. It trusts the plane's certificate in one of three ways
//! ([`Trust`]):
//!
//! - [`Trust::Pinned`], for `join`: the server must send, beside its own certificate, a CA
//!   certificate whose SHA-256 is the pinned [`Fingerprint`]. That certificate is then the only
//!   root rustls's WebPKI verifier checks the chain and the host name against, and
//!   [`PlaneChannel::pinned_ca`] holds it once the connection is made;
//! - [`Trust::CaFile`]: the certificates of a PEM file, such as the runner directory's `ca.pem`,
//!   are the only roots;
//! - [`Trust::WebRoots`]: the web roots of `webpki-roots`.
//!
//! A plain `http://` URL is allowed only to a loopback host, so that no token crosses the network
//! unencrypted, and only with [`Trust::WebRoots`], as a pinned or given CA means TLS.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use hyper_util::rt::TokioIo;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::client::WebPkiServerVerifier;
use tokio_rustls::rustls::client::danger::{
    HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier,
};
use tokio_rustls::rustls::crypto::{
    CryptoProvider, ring, verify_tls12_signature, verify_tls13_signature,
};
use tokio_rustls::rustls::pki_types::pem::PemObject;
use tokio_rustls::rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use tokio_rustls::rustls::{
    self, ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme,
};
use tonic::codegen::http::Uri;
use tonic::transport::{Channel, Endpoint};

use crate::runner_dir::is_loopback;

/// The longest the connection, the TLS handshake included, may take.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);

/// The SHA-256 of a CA certificate's DER bytes, the `ca_fingerprint` of a connection string.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Fingerprint([u8; 32]);

impl Fingerprint {
    /// The fingerprint written as 64 hexadecimal digits, in either case, or `None`.
    pub fn parse(text: &str) -> Option<Fingerprint> {
        if text.len() != 64 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let mut bytes = [0; 32];
        for (byte, pair) in bytes.iter_mut().zip(text.as_bytes().chunks(2)) {
            let pair = std::str::from_utf8(pair).ok()?;
            *byte = u8::from_str_radix(pair, 16).ok()?;
        }
        Some(Fingerprint(bytes))
    }

    /// The fingerprint of the certificate `der`.
    pub fn of(der: &[u8]) -> Fingerprint {
        Fingerprint(Sha256::digest(der).into())
    }
}

impl std::fmt::Display for Fingerprint {
    /// The 64 lowercase hexadecimal digits.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for byte in self.0 {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

impl std::fmt::Debug for Fingerprint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Fingerprint({self})")
    }
}

/// How the channel trusts the plane's certificate.
#[derive(Clone, Debug)]
pub enum Trust {
    /// The CA certificate whose SHA-256 this is, which the server must send in its chain.
    Pinned(Fingerprint),
    /// The certificates of this PEM file.
    CaFile(PathBuf),
    /// The web roots of `webpki-roots`.
    WebRoots,
}

/// A connected channel to the plane.
#[derive(Debug)]
pub struct PlaneChannel {
    /// The channel, its connection made.
    pub channel: Channel,
    /// The DER bytes of the CA certificate that matched [`Trust::Pinned`], `None` under any other
    /// trust.
    pub pinned_ca: Option<Vec<u8>>,
}

/// Why the channel to the plane could not be made.
#[derive(Debug, thiserror::Error)]
pub enum ChannelError {
    /// The URL is not an `http://` or `https://` URL with a host.
    #[error("the plane URL {0} is not an http:// or https:// URL with a host")]
    InvalidUrl(String),
    /// A plain `http://` URL whose host is not a loopback host.
    #[error(
        "the plane URL {0} is plain http to a host that is not a loopback host: plain http is \
         allowed only to a loopback host, so tokens never cross the network unencrypted"
    )]
    PlainHttpNotLoopback(String),
    /// A plain `http://` URL with a pinned or given CA, which needs TLS.
    #[error("the plane URL {0} is plain http, but a CA can be pinned or given only over https")]
    CaOverPlainHttp(String),
    /// The CA file could not be read.
    #[error("cannot read the plane's CA file {}", .path.display())]
    CaFile {
        /// The file.
        path: PathBuf,
        /// What went wrong.
        #[source]
        source: std::io::Error,
    },
    /// The server's chain holds no CA certificate with the pinned fingerprint.
    #[error(
        "the plane's TLS chain holds no CA certificate whose SHA-256 is {0}: check the connection \
         string, and that the plane sends its CA certificate in its chain"
    )]
    FingerprintNotInChain(Fingerprint),
    /// The connection or its TLS handshake failed.
    #[error("cannot connect to the plane at {url}")]
    Connect {
        /// The URL.
        url: String,
        /// What went wrong.
        #[source]
        source: tonic::transport::Error,
    },
}

/// A byte stream the connector hands to tonic: a TCP stream, or TLS over one.
trait Stream: AsyncRead + AsyncWrite + Send + Unpin {}

impl<T: AsyncRead + AsyncWrite + Send + Unpin> Stream for T {}

/// Connect to the plane at `url`, trusting its certificate as `trust` says.
///
/// It refuses a URL that is not `http://` or `https://` with a host, a plain `http://` URL to a
/// host that is not a loopback host, and a plain `http://` URL with a CA. It then makes the
/// connection, the TLS handshake included, within [`CONNECT_TIMEOUT`]. Under [`Trust::Pinned`],
/// a chain without a CA certificate of the pinned fingerprint fails with
/// [`ChannelError::FingerprintNotInChain`].
pub async fn connect(url: &str, trust: Trust) -> Result<PlaneChannel, ChannelError> {
    let invalid = || ChannelError::InvalidUrl(url.to_owned());
    let uri: Uri = url.parse().map_err(|_| invalid())?;
    let host = uri
        .host()
        .filter(|host| !host.is_empty())
        .ok_or_else(invalid)?;
    let tls = match uri.scheme_str() {
        Some("https") => true,
        Some("http") => false,
        _ => return Err(invalid()),
    };
    let endpoint = Endpoint::from_shared(url.to_owned())
        .map_err(|_| invalid())?
        .connect_timeout(CONNECT_TIMEOUT);
    if !tls {
        if !is_loopback(host) {
            return Err(ChannelError::PlainHttpNotLoopback(url.to_owned()));
        }
        if !matches!(trust, Trust::WebRoots) {
            return Err(ChannelError::CaOverPlainHttp(url.to_owned()));
        }
        let channel = endpoint
            .connect_with_connector(tower::service_fn(|uri: Uri| async move {
                let tcp = tcp(&uri).await?;
                Ok::<_, std::io::Error>(TokioIo::new(Box::new(tcp) as Box<dyn Stream>))
            }))
            .await
            .map_err(|source| ChannelError::Connect {
                url: url.to_owned(),
                source,
            })?;
        return Ok(PlaneChannel {
            channel,
            pinned_ca: None,
        });
    }

    let bare = host
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(host);
    let server_name = ServerName::try_from(bare.to_owned()).map_err(|_| invalid())?;
    let provider = Arc::new(ring::default_provider());
    let builder = ClientConfig::builder_with_provider(provider.clone())
        .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])
        .map_err(|_| invalid())?;
    let pin = Arc::new(Mutex::new(PinOutcome::Unchecked));
    let mut config = match trust {
        Trust::Pinned(fingerprint) => builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(PinningVerifier {
                fingerprint,
                provider,
                outcome: pin.clone(),
            }))
            .with_no_client_auth(),
        Trust::CaFile(path) => {
            let roots = ca_file_roots(&path)?;
            builder.with_root_certificates(roots).with_no_client_auth()
        }
        Trust::WebRoots => {
            let roots = RootCertStore {
                roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
            };
            builder.with_root_certificates(roots).with_no_client_auth()
        }
    };
    config.alpn_protocols = vec![b"h2".to_vec()];
    let connector = TlsConnector::from(Arc::new(config));
    let connected = endpoint
        .connect_with_connector(tower::service_fn(move |uri: Uri| {
            let connector = connector.clone();
            let server_name = server_name.clone();
            async move {
                let tcp = tcp(&uri).await?;
                let stream = connector.connect(server_name, tcp).await?;
                Ok::<_, std::io::Error>(TokioIo::new(Box::new(stream) as Box<dyn Stream>))
            }
        }))
        .await;
    let outcome = std::mem::replace(
        &mut *pin.lock().unwrap_or_else(PoisonError::into_inner),
        PinOutcome::Unchecked,
    );
    let channel = match connected {
        Ok(channel) => channel,
        Err(source) => {
            return Err(match outcome {
                PinOutcome::Missing(fingerprint) => {
                    ChannelError::FingerprintNotInChain(fingerprint)
                }
                _ => ChannelError::Connect {
                    url: url.to_owned(),
                    source,
                },
            });
        }
    };
    let pinned_ca = match outcome {
        PinOutcome::Matched(der) => Some(der),
        _ => None,
    };
    Ok(PlaneChannel { channel, pinned_ca })
}

/// A TCP connection to `uri`'s host and port, the scheme's default port when it names none,
/// without Nagle's delay.
async fn tcp(uri: &Uri) -> std::io::Result<TcpStream> {
    let host = uri.host().unwrap_or_default();
    let host = host
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(host);
    let port = uri
        .port_u16()
        .unwrap_or(if uri.scheme_str() == Some("https") {
            443
        } else {
            80
        });
    let stream = TcpStream::connect((host, port)).await?;
    stream.set_nodelay(true)?;
    Ok(stream)
}

/// The certificates of the PEM file `path`, as roots.
fn ca_file_roots(path: &std::path::Path) -> Result<RootCertStore, ChannelError> {
    let failed = |source| ChannelError::CaFile {
        path: path.to_owned(),
        source,
    };
    let invalid = |what: String| failed(std::io::Error::new(std::io::ErrorKind::InvalidData, what));
    let mut roots = RootCertStore::empty();
    let certificates =
        CertificateDer::pem_file_iter(path).map_err(|error| invalid(error.to_string()))?;
    for certificate in certificates {
        let certificate = certificate.map_err(|error| invalid(error.to_string()))?;
        roots
            .add(certificate)
            .map_err(|error| invalid(error.to_string()))?;
    }
    if roots.is_empty() {
        return Err(invalid("it holds no certificate".to_owned()));
    }
    Ok(roots)
}

/// What the pinning verifier found in the server's chain.
#[derive(Debug)]
enum PinOutcome {
    /// It has not checked a chain, or the chain failed after the pin matched.
    Unchecked,
    /// The chain held no CA certificate with this fingerprint.
    Missing(Fingerprint),
    /// The chain held this CA certificate, which verified the chain and the host name.
    Matched(Vec<u8>),
}

/// The verifier of [`Trust::Pinned`]: it finds the CA certificate of the pinned fingerprint among
/// the certificates the server sent beside its own, and has rustls's WebPKI verifier check the
/// chain and the host name with that certificate as the only root.
#[derive(Debug)]
struct PinningVerifier {
    fingerprint: Fingerprint,
    provider: Arc<CryptoProvider>,
    outcome: Arc<Mutex<PinOutcome>>,
}

impl PinningVerifier {
    fn record(&self, outcome: PinOutcome) {
        *self.outcome.lock().unwrap_or_else(PoisonError::into_inner) = outcome;
    }
}

impl ServerCertVerifier for PinningVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let Some(ca) = intermediates
            .iter()
            .find(|certificate| Fingerprint::of(certificate) == self.fingerprint)
        else {
            self.record(PinOutcome::Missing(self.fingerprint));
            return Err(rustls::Error::General(format!(
                "the chain holds no CA certificate whose SHA-256 is {}",
                self.fingerprint
            )));
        };
        let mut roots = RootCertStore::empty();
        roots.add(ca.clone().into_owned())?;
        let webpki =
            WebPkiServerVerifier::builder_with_provider(Arc::new(roots), self.provider.clone())
                .build()
                .map_err(|error| rustls::Error::General(error.to_string()))?;
        webpki.verify_server_cert(end_entity, intermediates, server_name, ocsp_response, now)?;
        self.record(PinOutcome::Matched(ca.as_ref().to_vec()));
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::Fingerprint;

    #[test]
    fn a_fingerprint_reads_64_hex_digits_in_either_case() {
        let lower = "00ff".repeat(16);
        let fingerprint = Fingerprint::parse(&lower).expect("parses");
        assert_eq!(fingerprint.to_string(), lower);
        assert_eq!(Fingerprint::parse(&lower.to_uppercase()), Some(fingerprint));
    }

    #[test]
    fn a_fingerprint_refuses_other_text() {
        for text in [
            "",
            "00ff",
            &"0".repeat(63),
            &"0".repeat(65),
            &"g".repeat(64),
            &"00:ff".repeat(13),
        ] {
            assert_eq!(Fingerprint::parse(text), None, "{text}");
        }
    }

    #[test]
    fn a_fingerprint_is_the_sha256_of_the_bytes() {
        assert_eq!(
            Fingerprint::of(b"").to_string(),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }
}
