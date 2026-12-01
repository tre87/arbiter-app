// The TLS identity the web server presents: a self-signed certificate Arbiter makes and
// keeps in the data dir, or a certificate and key the user points at.

use std::io::BufReader;
use std::net::IpAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};

const CERT_FILE: &str = "cert.pem";
const KEY_FILE: &str = "key.pem";
// Unix seconds the generated certificate runs out at. Kept beside it so no X.509 parser
// is needed to show the date or to replace a certificate that has run out.
const EXPIRES_FILE: &str = "cert.expires";
const VALID_FOR: Duration = Duration::from_secs(365 * 24 * 3600);

pub struct Identity {
    pub config: Arc<rustls::ServerConfig>,
    // SHA-256 of the leaf certificate, as browsers show it: `AB:CD:…`.
    pub fingerprint: String,
    // Unix seconds; None for the user's own certificate.
    pub expires: Option<u64>,
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

pub fn fingerprint(der: &[u8]) -> String {
    Sha256::digest(der).iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":")
}

fn identity(cert_pem: &[u8], key_pem: &[u8], expires: Option<u64>) -> Result<Identity, String> {
    let certs = rustls_pemfile::certs(&mut BufReader::new(cert_pem))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("The certificate could not be read: {e}"))?;
    let leaf = certs.first().ok_or("The certificate file holds no certificate.")?;
    let fingerprint = fingerprint(leaf);
    let key = rustls_pemfile::private_key(&mut BufReader::new(key_pem))
        .map_err(|e| format!("The key could not be read: {e}"))?
        .ok_or("The key file holds no private key.")?;
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map_err(|e| format!("The certificate and key cannot be used together: {e}"))?;
    Ok(Identity { config: Arc::new(config), fingerprint, expires })
}

// The names and addresses a browser may reach this machine by, for the certificate.
fn subject_names(lan: Option<IpAddr>) -> Vec<String> {
    let mut names = vec!["localhost".to_string(), "127.0.0.1".to_string(), "::1".to_string()];
    if let Some(host) = sysinfo::System::host_name().filter(|h| !h.is_empty()) {
        let bare = host.trim_end_matches(".local").to_string();
        names.push(format!("{bare}.local"));
        names.push(bare);
    }
    names.extend(lan.map(|ip| ip.to_string()));
    names.dedup();
    names
}

// Makes a new certificate and key in `dir`, replacing any there.
pub fn generate(dir: &Path, lan: Option<IpAddr>) -> Result<Identity, String> {
    let e = |e: rcgen::Error| format!("The certificate could not be made: {e}");
    let mut params = rcgen::CertificateParams::new(subject_names(lan)).map_err(e)?;
    params.distinguished_name = rcgen::DistinguishedName::new();
    params.distinguished_name.push(rcgen::DnType::CommonName, "Arbiter web access");
    let now = time::OffsetDateTime::now_utc();
    // A day back: a browser whose clock runs behind would call it not yet valid.
    params.not_before = now - time::Duration::days(1);
    params.not_after = now + VALID_FOR;
    let key = rcgen::KeyPair::generate().map_err(e)?;
    let cert = params.self_signed(&key).map_err(e)?;
    let expires = now_secs() + VALID_FOR.as_secs();
    let made = identity(cert.pem().as_bytes(), key.serialize_pem().as_bytes(), Some(expires))?;

    let io = |e: std::io::Error| format!("The certificate could not be saved in {}: {e}", dir.display());
    std::fs::create_dir_all(dir).map_err(io)?;
    write_private(&dir.join(KEY_FILE), key.serialize_pem().as_bytes()).map_err(io)?;
    std::fs::write(dir.join(CERT_FILE), cert.pem()).map_err(io)?;
    std::fs::write(dir.join(EXPIRES_FILE), expires.to_string()).map_err(io)?;
    Ok(made)
}

fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let _ = std::fs::remove_file(path);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)?.write_all(bytes)
}

// The certificate in `dir`, or a new one when there is none, it cannot be read, or it
// has run out.
pub fn load_or_generate(dir: &Path, lan: Option<IpAddr>) -> Result<Identity, String> {
    let read = || {
        let expires: u64 = std::fs::read_to_string(dir.join(EXPIRES_FILE)).ok()?.trim().parse().ok()?;
        if expires <= now_secs() {
            return None;
        }
        let cert = std::fs::read(dir.join(CERT_FILE)).ok()?;
        let key = std::fs::read(dir.join(KEY_FILE)).ok()?;
        identity(&cert, &key, Some(expires)).ok()
    };
    match read() {
        Some(found) => Ok(found),
        None => generate(dir, lan),
    }
}

pub fn load_own(cert: &Path, key: &Path) -> Result<Identity, String> {
    let read = |p: &Path| std::fs::read(p).map_err(|e| format!("{} could not be read: {e}", p.display()));
    identity(&read(cert)?, &read(key)?, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("arbiter-web-cert-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn a_generated_certificate_is_kept_until_a_new_one_is_asked_for() {
        let dir = scratch("keep");
        let first = load_or_generate(&dir, Some("10.1.2.3".parse().unwrap())).unwrap();
        assert_eq!(first.fingerprint.len(), 32 * 3 - 1);
        assert!(first.expires.unwrap() > now_secs() + 300 * 24 * 3600);
        let again = load_or_generate(&dir, None).unwrap();
        assert_eq!(first.fingerprint, again.fingerprint);
        let new = generate(&dir, None).unwrap();
        assert_ne!(first.fingerprint, new.fingerprint);
        assert_eq!(load_or_generate(&dir, None).unwrap().fingerprint, new.fingerprint);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.join(KEY_FILE)).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_certificate_that_ran_out_is_replaced() {
        let dir = scratch("expired");
        let first = generate(&dir, None).unwrap();
        std::fs::write(dir.join(EXPIRES_FILE), "1000").unwrap();
        assert_ne!(load_or_generate(&dir, None).unwrap().fingerprint, first.fingerprint);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_own_certificate_must_come_with_its_own_key() {
        let (a, b) = (scratch("own-a"), scratch("own-b"));
        let made = generate(&a, None).unwrap();
        generate(&b, None).unwrap();
        let own = load_own(&a.join(CERT_FILE), &a.join(KEY_FILE)).unwrap();
        assert_eq!(own.fingerprint, made.fingerprint);
        assert!(own.expires.is_none());
        assert!(load_own(&a.join(CERT_FILE), &b.join(KEY_FILE)).is_err(), "another certificate's key");
        assert!(load_own(&a.join(KEY_FILE), &a.join(KEY_FILE)).is_err(), "no certificate in the file");
        assert!(load_own(&a.join("missing.pem"), &a.join(KEY_FILE)).is_err());
        let _ = std::fs::remove_dir_all(&a);
        let _ = std::fs::remove_dir_all(&b);
    }
}
