use crate::{ImapError, TlsOptions};
use rustls::{
    ClientConfig, DigitallySignedStruct, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::{CryptoProvider, ring, verify_tls12_signature, verify_tls13_signature},
    pki_types::{CertificateDer, ServerName, UnixTime, pem::PemObject},
};
use std::sync::Arc;

// rustls déconseille `ring` (pas d'échange post-quantique) mais c'est le choix du workspace.
#[allow(deprecated)]
pub(crate) fn client_config(options: &TlsOptions) -> Result<Arc<ClientConfig>, ImapError> {
    let provider = Arc::new(ring::default_provider());
    let fail = |e: rustls::Error| ImapError::Tls(e.to_string());
    let verifier: Arc<dyn ServerCertVerifier> = match options.pinned_sha256 {
        Some(pin) => Arc::new(Pinned {
            pin,
            provider: provider.clone(),
        }),
        None => {
            let extra = match &options.extra_ca_pem {
                Some(pem) => {
                    let certs: Result<Vec<_>, _> = CertificateDer::pem_slice_iter(pem).collect();
                    match certs {
                        Ok(c) if !c.is_empty() => c,
                        _ => return Err(ImapError::Config("autorité PEM illisible".into())),
                    }
                }
                None => Vec::new(),
            };
            Arc::new(
                rustls_platform_verifier::Verifier::new_with_extra_roots(extra, provider.clone())
                    .map_err(fail)?,
            )
        }
    };
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(fail)?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    Ok(Arc::new(config))
}

/// Accepte le seul certificat dont l'empreinte est épinglée. La signature de la poignée de main
/// reste vérifiée : sans elle, présenter une copie du certificat suffirait.
#[derive(Debug)]
struct Pinned {
    pin: [u8; 32],
    provider: Arc<CryptoProvider>,
}

#[allow(deprecated)]
fn sha256(data: &[u8]) -> Option<Vec<u8>> {
    let suite = ring::cipher_suite::TLS13_AES_128_GCM_SHA256.tls13()?;
    Some(suite.common.hash_provider.hash(data).as_ref().to_vec())
}

impl ServerCertVerifier for Pinned {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if sha256(end_entity).is_some_and(|h| h == self.pin) {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::General(
                "l'empreinte du certificat ne correspond pas".into(),
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        let algorithms = &self.provider.signature_verification_algorithms;
        verify_tls12_signature(message, cert, dss, algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        let algorithms = &self.provider.signature_verification_algorithms;
        verify_tls13_signature(message, cert, dss, algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}
