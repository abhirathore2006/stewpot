//! TLS configuration for non-loopback WebSocket binds (CSEC-4).

use std::io;
use std::path::Path;
use std::sync::Arc;

use tokio_rustls::rustls::pki_types::pem::PemObject;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer};
use tokio_rustls::rustls::{self, ServerConfig};

/// Build a TLS server configuration from PEM files: a certificate chain and its
/// private key. Uses the `ring` provider and rustls' safe protocol defaults
/// (TLS 1.2 and 1.3). On unix the key file must not be accessible by group or
/// other.
pub fn load_tls_config(
    cert_chain_pem: &Path,
    private_key_pem: &Path,
) -> io::Result<Arc<ServerConfig>> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(private_key_pem)?.permissions().mode();
        if mode & 0o077 != 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "TLS private key file must not be readable by group or other (chmod 600)",
            ));
        }
    }
    let certs = CertificateDer::pem_file_iter(cert_chain_pem)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("certificate file: {e}")))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| {
            io::Error::new(io::ErrorKind::InvalidData, format!("certificate file: {e}"))
        })?;
    if certs.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "certificate file holds no certificate",
        ));
    }
    let key = PrivateKeyDer::from_pem_file(private_key_pem).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "private key file holds no usable key",
        )
    })?;
    tls_config(certs, key)
}

/// Build a TLS server configuration from DER certificates and key.
///
/// Uses rustls' `ring` provider, which builds everywhere without a C toolchain
/// beyond `cc` but has no post-quantum key exchange. Callers who want the
/// `aws-lc-rs` provider can build their own [`ServerConfig`] and put it in
/// [`WsConfig::tls`](crate::WsConfig::tls).
#[allow(deprecated)] // ring::default_provider: deprecated only for lacking PQ key exchange.
pub fn tls_config(
    certs: Vec<CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
) -> io::Result<Arc<ServerConfig>> {
    let cfg =
        ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .map_err(io::Error::other)?
            .with_no_client_auth()
            .with_single_cert(certs, key)
            .map_err(|e| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("certificate and key do not match: {e}"),
                )
            })?;
    Ok(Arc::new(cfg))
}
