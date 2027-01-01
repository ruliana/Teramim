//! TLS on rustls: the primitives under (teramim tls).
//!
//! A connection here does no input or output of its own. Scheme code moves
//! the encrypted bytes between it and the socket's port, so a connection
//! waits as any port does, and threads, fibers and the collector go on.
//! What the peer sends goes in with `%tls-input!`, what is to be sent comes
//! out of `%tls-output`.

use super::bytevectors as bv;
use super::{Builder, Error, R, range_arg};
use crate::object::{self as o, FALSE, UNSPECIFIED, Value};
use crate::prim;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::client::Resumption;
use rustls::crypto::{CryptoProvider, aws_lc_rs, verify_tls12_signature, verify_tls13_signature};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::{CertificateError, ClientConfig, ClientConnection, Connection, DigitallySignedStruct};
use rustls::{RootCertStore, ServerConfig, ServerConnection, SignatureScheme};
use std::collections::VecDeque;
use std::io::{Read, Write};
use crate::sync::Mutex;
use std::sync::{Arc, LazyLock, OnceLock};

static T_TLS: OnceLock<u16> = OnceLock::new();
static PROVIDER: LazyLock<Arc<CryptoProvider>> = LazyLock::new(|| Arc::new(aws_lc_rs::default_provider()));

struct Tls {
    conn: Connection,
    /// The server a client asked for; a server's is empty.
    peer: String,
    /// Bytes from the peer that rustls has not taken: it takes no more
    /// while decrypted ones wait for a reader.
    input: VecDeque<u8>,
}

/// Counted as external memory for each connection (an estimate: rustls
/// buffers up to 64 KB of output and a record of input).
const BYTES: usize = 64 << 10;

impl Tls {
    fn object(conn: Connection, peer: String) -> Value {
        let tls = Box::new(Mutex::new(Tls { conn, peer, input: VecDeque::new() }));
        let v = o::alloc_object(*T_TLS.get().unwrap(), 1, Value::fix(0));
        let p = Box::into_raw(tls);
        o::set_raw(v, 0, p as usize);
        o::weak::add_finalizer(v, p as usize, BYTES, |p, _| drop(unsafe { Box::from_raw(p as *mut Mutex<Tls>) }));
        v
    }

    /// Hand rustls the input it takes: whether it took any.
    fn advance(&mut self) -> Result<bool, rustls::Error> {
        let before = self.input.len();
        // 0: the peer has said goodbye. An error: rustls is full of
        // decrypted bytes. (An empty input would mean the end to it.)
        while !self.input.is_empty() && self.conn.read_tls(&mut self.input).is_ok_and(|n| n > 0) {
            self.conn.process_new_packets()?;
        }
        Ok(self.input.len() < before)
    }

    fn failure(&self, e: rustls::Error) -> Failure {
        Failure(e, self.peer.clone())
    }
}

struct Failure(rustls::Error, String);

impl From<Failure> for Error {
    /// A refused certificate throws what Guile's (web client) throws, with
    /// #f for the certificate (GnuTLS's object there) and rustls' words for
    /// the statuses. Anything else is a `tls-error`.
    fn from(Failure(e, peer): Failure) -> Error {
        let (reason, detail) = match e {
            rustls::Error::InvalidCertificate(
                e @ (CertificateError::NotValidForName | CertificateError::NotValidForNameContext { .. }),
            ) => ("host-mismatch", o::string(&e.to_string())),
            rustls::Error::InvalidCertificate(CertificateError::UnknownIssuer) => {
                ("invalid-certificate", o::string("signed by no authority in the certificate directory"))
            }
            // webpki's own: CaUsedAsEndEntity, an authority's certificate
            // where a server's should be.
            rustls::Error::InvalidCertificate(CertificateError::Other(e)) => {
                ("invalid-certificate", o::string(&e.to_string()))
            }
            rustls::Error::InvalidCertificate(e) => ("invalid-certificate", o::string(&e.to_string())),
            e => return error(e.to_string()),
        };
        let args = [o::intern(reason), FALSE, o::string(&peer), o::list(&[detail])];
        Error::KeyArgs(o::intern("tls-certificate-error"), o::list(&args))
    }
}

fn error(msg: String) -> Error {
    Error::throw("tls-error", None, "TLS: ~A", vec![o::string(&msg)], None)
}

/// Run `f` on connection `v`. `f` makes no Scheme object: the lock is held.
fn with<T>(v: Value, who: &str, f: impl FnOnce(&mut Tls) -> T) -> R<T> {
    if !o::is(v, *T_TLS.get().unwrap()) {
        return Err(Error::wrong_type(who, 1, "TLS connection", v));
    }
    let tls = unsafe { &*(o::get_raw(v, 0) as *const Mutex<Tls>) };
    Ok(f(&mut tls.lock().unwrap()))
}

/// For `#:verify-certificate? #f`: any certificate will do, but the server
/// must hold its key.
#[derive(Debug)]
struct AnyCertificate;

impl ServerCertVerifier for AnyCertificate {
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
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(message, cert, dss, &PROVIDER.signature_verification_algorithms)
    }
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(message, cert, dss, &PROVIDER.signature_verification_algorithms)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        PROVIDER.signature_verification_algorithms.supported_schemes()
    }
}

fn client(server: &str, authorities: Option<&[u8]>) -> Result<Connection, String> {
    let name = ServerName::try_from(server.to_string()).map_err(|_| format!("not a host name: {server}"))?;
    let config = ClientConfig::builder_with_provider(PROVIDER.clone())
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?;
    let config = match authorities {
        Some(pem) => {
            let mut roots = RootCertStore::empty();
            // A system's directory can hold a certificate that does not parse.
            roots.add_parsable_certificates(CertificateDer::pem_slice_iter(pem).flatten());
            config.with_root_certificates(roots)
        }
        None => config.dangerous().with_custom_certificate_verifier(Arc::new(AnyCertificate)),
    };
    let mut config = config.with_no_client_auth();
    // Each connection has its own configuration: no session to resume.
    config.resumption = Resumption::disabled();
    Ok(ClientConnection::new(Arc::new(config), name).map_err(|e| e.to_string())?.into())
}

fn server(chain: &[u8], key: &[u8]) -> Result<Connection, String> {
    let chain = CertificateDer::pem_slice_iter(chain).collect::<Result<_, _>>().map_err(|e| format!("certificate: {e}"))?;
    let key = PrivateKeyDer::from_pem_slice(key).map_err(|e| format!("private key: {e}"))?;
    let mut config = ServerConfig::builder_with_provider(PROVIDER.clone())
        .with_safe_default_protocol_versions()
        .and_then(|c| c.with_no_client_auth().with_single_cert(chain, key))
        .map_err(|e| e.to_string())?;
    // As above: a ticket would name a session that nothing keeps.
    config.send_tls13_tickets = 0;
    Ok(ServerConnection::new(Arc::new(config)).map_err(|e| e.to_string())?.into())
}

pub fn register(b: &mut Builder) {
    T_TLS.get_or_init(|| {
        o::register_type(o::TypeDesc { name: "tls-connection", scan: o::Scan::None, print: None, equal: None })
    });
    // (%tls-client HOST AUTHORITIES): AUTHORITIES is PEM text, or #f to
    // accept any certificate.
    prim!(b, "%tls-client", 2, 2, 0, |c, a| {
        if !o::is_string(a[0]) {
            return Err(Error::wrong_type("%tls-client", 1, "string", a[0]));
        }
        let host = o::string_to_rust(a[0]);
        let pem = if a[1] == FALSE { None } else { Some(&*bv::bytes(bv::bv_arg(a[1], "%tls-client", 2)?)) };
        Ok(Tls::object(client(&host, pem).map_err(error)?, host))
    });
    // (%tls-server CHAIN KEY), both PEM text.
    prim!(b, "%tls-server", 2, 2, 0, |c, a| {
        let chain = bv::bytes(bv::bv_arg(a[0], "%tls-server", 1)?);
        let key = bv::bytes(bv::bv_arg(a[1], "%tls-server", 2)?);
        Ok(Tls::object(server(chain, key).map_err(error)?, String::new()))
    });
    prim!(b, "%tls-input!", 2, 2, 0, |c, a| {
        let bytes = bv::bytes(bv::bv_arg(a[1], "%tls-input!", 2)?);
        with(a[0], "%tls-input!", |t| t.input.extend(&*bytes))?;
        Ok(UNSPECIFIED)
    });
    // What is to be sent now: a bytevector, empty when there is nothing.
    prim!(b, "%tls-output", 1, 1, 0, |c, a| {
        let mut out = Vec::new();
        with(a[0], "%tls-output", |t| {
            while t.conn.wants_write() {
                let _ = t.conn.write_tls(&mut out); // memory: does not fail
            }
        })?;
        Ok(bv::from_bytes(&out, 0))
    });
    // Go on with the handshake: whether it needs more input.
    prim!(b, "%tls-handshaking?", 1, 1, 0, |c, a| {
        let more = with(a[0], "%tls-handshaking?", |t| match t.advance() {
            Ok(_) => Ok(t.conn.is_handshaking()),
            Err(e) => Err(t.failure(e)),
        })??;
        Ok(Value::bool(more))
    });
    // (%tls-read! CONNECTION BV START END): how many bytes; 0 at the end,
    // #f when it needs more input.
    prim!(b, "%tls-read!", 4, 4, 0, |c, a| {
        let dst = bv::mut_bv_arg(a[1], "%tls-read!", 2)?;
        let (start, end) = range_arg(a, 2, bv::len(dst))?;
        let dst = &mut bv::bytes(dst)[start..end];
        let n = with(a[0], "%tls-read!", |t| -> Result<_, Failure> {
            loop {
                match t.conn.reader().read(dst) {
                    Ok(n) => return Ok(Some(n)),
                    // Nothing decrypted is left (the only error).
                    Err(_) if t.advance().map_err(|e| t.failure(e))? => {}
                    Err(_) => return Ok(None),
                }
            }
        })??;
        Ok(n.map_or(FALSE, |n| Value::fix(n as i64)))
    });
    // (%tls-write! CONNECTION BV START END): how many bytes it took.
    prim!(b, "%tls-write!", 4, 4, 0, |c, a| {
        let src = bv::bv_arg(a[1], "%tls-write!", 2)?;
        let (start, end) = range_arg(a, 2, bv::len(src))?;
        let src = &bv::bytes(src)[start..end];
        let n = with(a[0], "%tls-write!", |t| t.conn.writer().write(src))?.map_err(|e| error(e.to_string()))?;
        Ok(Value::fix(n as i64))
    });
    // The last thing to send: the goodbye of this side.
    prim!(b, "%tls-close!", 1, 1, 0, |c, a| {
        with(a[0], "%tls-close!", |t| t.conn.send_close_notify())?;
        Ok(UNSPECIFIED)
    });
}
