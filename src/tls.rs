//! TLS roots for HTTP: built-in webpki roots plus an optional extra CA bundle.
use rustls::{ClientConfig, RootCertStore};
use std::sync::{Arc, OnceLock};

/// Path of an extra PEM CA bundle to trust beside the built-in roots: `NIB_CA_FILE`, else
/// `SSL_CERT_FILE`. Egress proxies that re-sign TLS (e.g. Sailbox credential injection) publish
/// their CA this way; without it nib cannot reach the API through them.
pub fn extra_ca_file() -> Option<std::path::PathBuf> {
    ["NIB_CA_FILE", "SSL_CERT_FILE"]
        .iter()
        .filter_map(std::env::var_os)
        .find(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
}

/// Built-in webpki roots plus every certificate in `extra_ca_file()`; unreadable or invalid
/// entries are skipped so a bad bundle never removes the default roots.
pub fn tls_roots() -> RootCertStore {
    let mut roots = RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    if let Some(path) = extra_ca_file() {
        add_pem_roots(&mut roots, &path);
    }
    roots
}

pub fn add_pem_roots(roots: &mut RootCertStore, path: &std::path::Path) -> usize {
    use rustls::pki_types::{pem::PemObject, CertificateDer};
    let Ok(iter) = CertificateDer::pem_file_iter(path) else {
        return 0;
    };
    let mut added = 0;
    for cert in iter.flatten() {
        if roots.add(cert).is_ok() {
            added += 1;
        }
    }
    added
}

/// rustls client config for HTTP (ureq): same roots as the WebSocket client, no ALPN override.
pub fn http_tls_config() -> Arc<ClientConfig> {
    static CFG: OnceLock<Arc<ClientConfig>> = OnceLock::new();
    CFG.get_or_init(|| {
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let cfg = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("rustls default protocol versions")
            .with_root_certificates(tls_roots())
            .with_no_client_auth();
        Arc::new(cfg)
    })
    .clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extra_ca_bundle_adds_roots_and_bad_bundle_keeps_defaults() {
        let base = RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned()).len();
        let mut roots = RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let pem =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/extra-ca.pem");
        assert_eq!(add_pem_roots(&mut roots, &pem), 1);
        assert_eq!(roots.len(), base + 1);
        let missing = std::path::Path::new("/nonexistent/nib-ca.pem");
        assert_eq!(add_pem_roots(&mut roots, missing), 0);
        assert_eq!(roots.len(), base + 1);
    }
}
