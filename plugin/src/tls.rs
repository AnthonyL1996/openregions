//! Both TLS sides. The game: TLS 1.0 with OpenSSL 0.9.8g, RSA key exchange, no SNI. The server:
//! TLS 1.2 or newer, always verified. Only this process offers the old side, only on 127.0.0.1.

use openssl::asn1::{Asn1Integer, Asn1Time};
use openssl::bn::{BigNum, MsbOption};
use openssl::error::ErrorStack;
use openssl::hash::MessageDigest;
use openssl::pkey::{PKey, Private};
use openssl::rsa::Rsa;
use openssl::ssl::{Ssl, SslContext, SslContextBuilder, SslMethod, SslMode, SslOptions, SslStream, SslVerifyMode, SslVersion};
use openssl::x509::extension::{BasicConstraints, ExtendedKeyUsage, KeyUsage, SubjectAlternativeName};
use openssl::x509::store::X509StoreBuilder;
use openssl::x509::verify::X509CheckFlags;
use openssl::x509::{X509, X509Builder, X509Name};
use crate::net::Stream;
use std::path::Path;
use std::ptr;
use windows_sys::Win32::Foundation::{CRYPT_E_NOT_FOUND, GetLastError};
use windows_sys::Win32::Security::Cryptography::{
    CTL_USAGE, CertCloseStore, CertEnumCertificatesInStore, CertGetEnhancedKeyUsage, CertOpenSystemStoreW,
};

unsafe extern "C" {
    fn OPENSSL_thread_stop();
    fn OPENSSL_init_crypto(options: u64, settings: *const std::ffi::c_void) -> std::ffi::c_int;
}

/// Call once, before anything else from OpenSSL: no configuration file is read (its built-in
/// path is a folder any user could make) and nothing runs at process exit.
pub fn init() {
    const NO_LOAD_CONFIG: u64 = 0x80;
    const NO_ATEXIT: u64 = 0x0008_0000;
    // SAFETY: a plain call without settings; safe to repeat.
    unsafe { OPENSSL_init_crypto(NO_LOAD_CONFIG | NO_ATEXIT, ptr::null()) };
    openssl_sys::init();
}

/// Frees OpenSSL's memory of the current thread; a static OpenSSL on Windows is never told.
/// Every thread that used TLS ends with this, after its connections are gone.
pub fn thread_done() {
    // SAFETY: no OpenSSL object of this thread is used afterwards.
    unsafe { OPENSSL_thread_stop() };
}

fn text<E: std::fmt::Display>(what: &str) -> impl Fn(E) -> String {
    move |error| format!("{what}: {error}")
}

fn modes(builder: &mut SslContextBuilder) {
    builder.set_mode(SslMode::AUTO_RETRY | SslMode::ENABLE_PARTIAL_WRITE | SslMode::ACCEPT_MOVING_WRITE_BUFFER | SslMode::RELEASE_BUFFERS);
}

fn certificate(cn: &str, days: i64, key: &PKey<Private>) -> Result<X509Builder, ErrorStack> {
    let mut name = X509Name::builder()?;
    name.append_entry_by_text("CN", cn)?;
    name.append_entry_by_text("O", "OpenRegions")?;
    let name = name.build();
    let mut serial = BigNum::new()?;
    serial.rand(127, MsbOption::ONE, false)?;
    let now = (crate::log::now_ms() / 1000) as i64;
    let mut cert = X509::builder()?;
    cert.set_version(2)?;
    let serial: Asn1Integer = serial.to_asn1_integer()?;
    cert.set_serial_number(&serial)?;
    cert.set_subject_name(&name)?;
    cert.set_issuer_name(&name)?;
    cert.set_pubkey(key)?;
    let (from, to) = (Asn1Time::from_unix((now - 86_400) as _)?, Asn1Time::from_unix((now + days * 86_400) as _)?);
    cert.set_not_before(&from)?;
    cert.set_not_after(&to)?;
    Ok(cert)
}

struct Identity {
    ca: X509,
    leaf: X509,
    key: PKey<Private>,
}

/// A new authority and certificate for this one start. The authority's key is gone when this
/// returns, so nobody can ever sign for another name with it. Same form as `kit_certs.py`.
fn make_identity() -> Result<Identity, ErrorStack> {
    let make_key = || Rsa::generate(2048).and_then(PKey::from_rsa);
    let other = std::thread::spawn(move || {
        let key = make_key();
        thread_done();
        key
    });
    let ca_key = make_key()?;
    let key = match other.join() {
        Ok(key) => key?,
        Err(_) => make_key()?,
    };
    let mut ca = certificate("OpenRegions on this PC", 30, &ca_key)?;
    ca.append_extension(BasicConstraints::new().critical().ca().pathlen(0).build()?)?;
    ca.append_extension(KeyUsage::new().critical().key_cert_sign().crl_sign().build()?)?;
    ca.sign(&ca_key, MessageDigest::sha256())?;
    let ca = ca.build();
    let mut leaf = certificate("127.0.0.1", 30, &key)?;
    leaf.set_issuer_name(ca.subject_name())?;
    leaf.append_extension(BasicConstraints::new().critical().build()?)?;
    leaf.append_extension(KeyUsage::new().critical().digital_signature().key_encipherment().build()?)?;
    leaf.append_extension(ExtendedKeyUsage::new().server_auth().build()?)?;
    let san = SubjectAlternativeName::new().ip("127.0.0.1").dns("localhost").build(&leaf.x509v3_context(Some(&ca), None))?;
    leaf.append_extension(san)?;
    leaf.sign(&ca_key, MessageDigest::sha256())?;
    Ok(Identity { ca, leaf: leaf.build(), key })
}

/// The side the game connects to, and the new authority for the game's trust. All of it lives in
/// memory only.
pub fn game_side() -> Result<(SslContext, Vec<u8>), String> {
    let make = || -> Result<(SslContext, Vec<u8>), ErrorStack> {
        let mut builder = SslContext::builder(SslMethod::tls_server())?;
        builder.set_min_proto_version(Some(SslVersion::TLS1))?;
        builder.set_max_proto_version(Some(SslVersion::TLS1_2))?;
        builder.set_cipher_list("AES256-SHA:AES128-SHA:@SECLEVEL=0")?;
        builder.set_options(SslOptions::NO_RENEGOTIATION | SslOptions::NO_COMPRESSION | SslOptions::NO_TICKET);
        builder.set_session_id_context(b"openregions")?;
        modes(&mut builder);
        let identity = make_identity()?;
        builder.set_certificate(&identity.leaf)?;
        builder.set_private_key(&identity.key)?;
        builder.check_private_key()?;
        Ok((builder.build(), identity.ca.to_der()?))
    };
    make().map_err(text("OpenSSL"))
}

/// Certificates that Windows trusts for servers.
fn windows_roots() -> Vec<X509> {
    let mut found = Vec::new();
    let name: Vec<u16> = "ROOT\0".encode_utf16().collect();
    // SAFETY: the store stays open during the loop; each context is freed by the next call of
    // the enumeration, and the encoded bytes are copied before that.
    unsafe {
        let store = CertOpenSystemStoreW(0, name.as_ptr());
        if store.is_null() {
            return found;
        }
        let mut context = CertEnumCertificatesInStore(store, ptr::null());
        while !context.is_null() {
            if serves_tls(context) {
                let der = std::slice::from_raw_parts((*context).pbCertEncoded, (*context).cbCertEncoded as usize);
                found.extend(X509::from_der(der));
            }
            context = CertEnumCertificatesInStore(store, context);
        }
        CertCloseStore(store, 0);
    }
    found
}

/// Whether Windows allows this root for web servers; some roots are for other uses only.
///
/// # Safety
/// `context` is a live certificate context.
unsafe fn serves_tls(context: *const windows_sys::Win32::Security::Cryptography::CERT_CONTEXT) -> bool {
    const SERVER_AUTH: &[u8] = b"1.3.6.1.5.5.7.3.1";
    // SAFETY: the buffer has the size the first call asked for, aligned for CTL_USAGE, and the
    // returned pointers point into it.
    unsafe {
        let mut size = 0_u32;
        if CertGetEnhancedKeyUsage(context, 0, ptr::null_mut(), &mut size) == 0 || size == 0 {
            return false;
        }
        let mut buffer = vec![0_usize; (size as usize).div_ceil(size_of::<usize>())];
        let usage: *mut CTL_USAGE = buffer.as_mut_ptr().cast();
        if CertGetEnhancedKeyUsage(context, 0, usage, &mut size) == 0 {
            return false;
        }
        if (*usage).cUsageIdentifier == 0 {
            return GetLastError() == CRYPT_E_NOT_FOUND as u32; // no limits; otherwise: no use at all
        }
        std::slice::from_raw_parts((*usage).rgpszUsageIdentifier, (*usage).cUsageIdentifier as usize)
            .iter()
            .any(|id| std::ffi::CStr::from_ptr((*id).cast()).to_bytes() == SERVER_AUTH)
    }
}

/// The side towards the server. `ca_file` replaces the trusted roots.
pub fn server_side(ca_file: Option<&Path>) -> Result<SslContext, String> {
    let bad = text("OpenSSL");
    let mut store = X509StoreBuilder::new().map_err(&bad)?;
    let roots = match ca_file {
        Some(path) => X509::stack_from_pem(&std::fs::read(path).map_err(text("ca_file"))?).map_err(text("ca_file"))?,
        None => {
            let mut roots = X509::stack_from_pem(include_bytes!("../public_roots.txt")).map_err(&bad)?;
            roots.extend(windows_roots());
            roots
        }
    };
    if roots.is_empty() {
        return Err("no trusted roots".into());
    }
    for root in roots {
        store.add_cert(root).map_err(&bad)?;
    }
    let mut builder = SslContext::builder(SslMethod::tls_client()).map_err(&bad)?;
    builder.set_cert_store(store.build());
    builder.set_verify(SslVerifyMode::PEER);
    builder.set_min_proto_version(Some(SslVersion::TLS1_2)).map_err(&bad)?;
    builder.set_cipher_list("HIGH:!aNULL:!eNULL:!MD5:!RC4:!3DES:!PSK:!SRP:!kRSA").map_err(&bad)?;
    builder.set_options(SslOptions::NO_COMPRESSION | SslOptions::NO_RENEGOTIATION);
    modes(&mut builder);
    Ok(builder.build())
}

pub fn connect(context: &SslContext, host: &str, stream: Stream) -> Result<SslStream<Stream>, String> {
    let bad = text("OpenSSL");
    let mut ssl = Ssl::new(context).map_err(&bad)?;
    ssl.set_hostname(host).map_err(&bad)?;
    let check = ssl.param_mut();
    check.set_hostflags(X509CheckFlags::NO_PARTIAL_WILDCARDS);
    check.set_host(host).map_err(&bad)?;
    ssl.connect(stream).map_err(|e| {
        let verify = e.ssl_verify_reason();
        verify.unwrap_or_else(|| "handshake failed".into())
    })
}

/// Why the server's certificate was refused, if that was it.
trait VerifyReason {
    fn ssl_verify_reason(&self) -> Option<String>;
}

impl VerifyReason for openssl::ssl::HandshakeError<Stream> {
    fn ssl_verify_reason(&self) -> Option<String> {
        let openssl::ssl::HandshakeError::Failure(mid) = self else { return None };
        let result = mid.ssl().verify_result();
        (result != openssl::x509::X509VerifyResult::OK).then(|| format!("certificate: {}", result.error_string()))
    }
}

pub fn accept(context: &SslContext, stream: Stream) -> Option<SslStream<Stream>> {
    Ssl::new(context).ok()?.accept(stream).ok()
}

#[cfg(test)]
mod tests {
    #[test]
    fn roots_load() {
        super::init();
        assert!(super::windows_roots().len() > 5);
        assert!(super::server_side(None).is_ok());
    }
}
