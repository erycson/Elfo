//! TLS client of the logging drivers (rustls): the roots of Windows, or the authority, client
//! certificate and name checks that the driver's options choose.

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, ring, verify_tls12_signature, verify_tls13_signature};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::{
    ClientConfig, ClientConnection, DigitallySignedStruct, RootCertStore, SignatureScheme,
    StreamOwned,
};
use std::net::TcpStream;
use std::sync::Arc;

#[derive(Default)]
pub struct Options<'a> {
    /// PEM file of the only authority to trust.
    pub ca: Option<&'a str>,
    /// PEM files of the client's certificate and key.
    pub cert: Option<&'a str>,
    pub key: Option<&'a str>,
    pub skip_verify: bool,
    /// The name the server's certificate must have, if not the one dialed.
    pub name: Option<&'a str>,
}

#[derive(Clone)]
pub struct Tls {
    config: Arc<ClientConfig>,
    name: Option<String>,
}

pub type Stream = StreamOwned<ClientConnection, TcpStream>;

#[derive(Debug)]
struct Anything(Arc<CryptoProvider>);

impl ServerCertVerifier for Anything {
    fn verify_server_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signed: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(
            message,
            cert,
            signed,
            &self.0.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signed: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(
            message,
            cert,
            signed,
            &self.0.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

/// The certification authorities Windows trusts.
fn system_roots() -> RootCertStore {
    use windows_sys::Win32::Security::Cryptography::{
        CertCloseStore, CertEnumCertificatesInStore, CertOpenSystemStoreW,
    };
    let mut roots = RootCertStore::empty();
    let name: Vec<u16> = "ROOT\0".encode_utf16().collect();
    // SAFETY: the store is enumerated with the handle it gave; each context is read while valid.
    unsafe {
        let store = CertOpenSystemStoreW(0, name.as_ptr());
        if store.is_null() {
            return roots;
        }
        let mut context = std::ptr::null_mut();
        loop {
            context = CertEnumCertificatesInStore(store, context);
            if context.is_null() {
                break;
            }
            let der = std::slice::from_raw_parts(
                (*context).pbCertEncoded,
                (*context).cbCertEncoded as usize,
            );
            // Certificates rustls cannot read are left out.
            let _ = roots.add(CertificateDer::from(der.to_vec()));
        }
        CertCloseStore(store, 0);
    }
    roots
}

fn certificates(path: &str) -> Result<Vec<CertificateDer<'static>>, String> {
    let list: Result<Vec<_>, _> = CertificateDer::pem_file_iter(path)
        .map_err(|e| format!("could not read {path}: {e}"))?
        .collect();
    let list = list.map_err(|e| format!("could not read {path}: {e}"))?;
    if list.is_empty() {
        return Err(format!("no certificate in {path}"));
    }
    Ok(list)
}

impl Tls {
    pub fn new(options: &Options) -> Result<Tls, String> {
        // `ring` builds with the C compiler Rust already needs; it has no post-quantum groups.
        #[allow(deprecated)]
        let provider = Arc::new(ring::default_provider());
        let builder = ClientConfig::builder_with_provider(provider.clone())
            .with_safe_default_protocol_versions()
            .map_err(|e| e.to_string())?;
        let builder = if options.skip_verify {
            builder
                .dangerous()
                .with_custom_certificate_verifier(Arc::new(Anything(provider)))
        } else {
            let roots = match options.ca {
                Some(path) => {
                    let mut roots = RootCertStore::empty();
                    for c in certificates(path)? {
                        roots.add(c).map_err(|e| e.to_string())?;
                    }
                    roots
                }
                None => system_roots(),
            };
            builder.with_root_certificates(roots)
        };
        let config = match (options.cert, options.key) {
            (Some(cert), Some(key)) => {
                let key = PrivateKeyDer::from_pem_file(key)
                    .map_err(|e| format!("could not load X509 key pair: {e}"))?;
                builder
                    .with_client_auth_cert(certificates(cert)?, key)
                    .map_err(|e| format!("could not load X509 key pair: {e}"))?
            }
            _ => builder.with_no_client_auth(),
        };
        Ok(Tls {
            config: Arc::new(config),
            name: options.name.map(str::to_string),
        })
    }

    /// The handshake with the server at the other end of `tcp`, dialed as `host`.
    pub fn connect(&self, tcp: TcpStream, host: &str) -> Result<Stream, String> {
        let name = self.name.as_deref().unwrap_or(host);
        let name = ServerName::try_from(name.trim_matches(['[', ']']).to_string())
            .map_err(|e| format!("tls: {e}"))?;
        let session =
            ClientConnection::new(self.config.clone(), name).map_err(|e| e.to_string())?;
        let mut stream = StreamOwned::new(session, tcp);
        while stream.conn.is_handshaking() {
            stream
                .conn
                .complete_io(&mut stream.sock)
                .map_err(|e| format!("tls: {e}"))?;
        }
        Ok(stream)
    }
}
