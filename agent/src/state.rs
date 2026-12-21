//! The state directory: the API token and the TLS certificate.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};

use crate::config::Config;
use crate::util::hex;

pub struct Tls {
    pub config: Arc<rustls::ServerConfig>,
    /// `sha256:<hex>` of the leaf certificate, for HA to pin.
    pub fingerprint: String,
}

pub fn ensure_dir(dir: &Path) -> Result<(), String> {
    if !dir.exists() {
        fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    Ok(())
}

/// Write `data` to a new file with `mode`, refusing to follow or replace
/// anything already there.
fn write_new(path: &Path, data: &[u8], mode: u32) -> Result<(), String> {
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    f.write_all(data).map_err(|e| format!("{}: {e}", path.display()))
}

pub fn token_path(dir: &Path) -> PathBuf {
    dir.join("token")
}

/// The bearer token every API call but `/v1/health` must carry. Generated
/// once (256 random bits) and kept, so pairing survives restarts.
pub fn token(dir: &Path, create: bool) -> Result<String, String> {
    let p = token_path(dir);
    match fs::read_to_string(&p) {
        Ok(t) => {
            let t = t.trim().to_string();
            if t.len() < 32 {
                return Err(format!("{}: token is shorter than 32 characters", p.display()));
            }
            Ok(t)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && create => {
            let mut b = [0u8; 32];
            aws_lc_rs::rand::fill(&mut b).map_err(|_| "no system randomness".to_string())?;
            let t = hex(&b);
            write_new(&p, format!("{t}\n").as_bytes(), 0o600)?;
            Ok(t)
        }
        Err(e) => Err(format!("{}: {e}", p.display())),
    }
}

pub fn fingerprint(cert: &CertificateDer<'_>) -> String {
    let d = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, cert.as_ref());
    format!("sha256:{}", hex(d.as_ref()))
}

fn generate(dir: &Path, hostname: &str) -> Result<(), String> {
    let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).map_err(|e| e.to_string())?;
    let mut names = vec!["localhost".to_string()];
    if !hostname.is_empty() && hostname != "localhost" {
        names.insert(0, hostname.to_string());
    }
    let mut params = rcgen::CertificateParams::new(names).map_err(|e| e.to_string())?;
    params.distinguished_name.push(rcgen::DnType::CommonName, format!("hostvane {hostname}"));
    let cert = params.self_signed(&key).map_err(|e| e.to_string())?;
    // Key first: a cert without its key is unusable, the reverse is regenerated.
    write_new(&dir.join("key.pem"), key.serialize_pem().as_bytes(), 0o600)?;
    write_new(&dir.join("cert.pem"), cert.pem().as_bytes(), 0o644)?;
    Ok(())
}

fn load_pem(cert: &Path, key: &Path) -> Result<(Vec<CertificateDer<'static>>, PrivateKeyDer<'static>), String> {
    let certs: Vec<_> = CertificateDer::pem_file_iter(cert)
        .map_err(|e| format!("{}: {e}", cert.display()))?
        .collect::<Result<_, _>>()
        .map_err(|e| format!("{}: {e}", cert.display()))?;
    if certs.is_empty() {
        return Err(format!("{}: no certificate found", cert.display()));
    }
    let key = PrivateKeyDer::from_pem_file(key).map_err(|e| format!("{}: {e}", key.display()))?;
    Ok((certs, key))
}

/// Load the operator's certificate, or the self-signed one in the state
/// directory (creating it the first time when `create`).
pub fn tls(cfg: &Config, hostname: &str, create: bool) -> Result<Tls, String> {
    let (cert, key) = match (&cfg.tls_cert, &cfg.tls_key) {
        (Some(c), Some(k)) => (c.clone(), k.clone()),
        _ => {
            let c = cfg.state_dir.join("cert.pem");
            let k = cfg.state_dir.join("key.pem");
            if !c.exists() || !k.exists() {
                if !create {
                    return Err(format!("{}: no certificate yet; start the agent once", c.display()));
                }
                let _ = fs::remove_file(&c);
                let _ = fs::remove_file(&k);
                generate(&cfg.state_dir, hostname)?;
            }
            (c, k)
        }
    };
    let (certs, key) = load_pem(&cert, &key)?;
    let fingerprint = fingerprint(&certs[0]);
    // aws-lc-rs, with X25519MLKEM768 preferred (the crate's
    // prefer-post-quantum feature); TLS 1.3 only.
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let mut sc = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| format!("TLS: {e}"))?
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map_err(|e| format!("TLS: {e}"))?;
    sc.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Tls { config: Arc::new(sc), fingerprint })
}

/// The address other machines most likely reach this one on: the source
/// address the kernel would pick for an outbound route (no packet is sent).
pub fn primary_ip() -> Option<std::net::IpAddr> {
    let s = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect("192.0.2.1:9").ok()?;
    s.local_addr().ok().map(|a| a.ip()).filter(|ip| !ip.is_unspecified())
}

/// `hostvane://host:port?token=…&fp=sha256:…`, pasted into HA's config flow.
pub fn pairing_string(host: &str, port: u16, token: &str, fingerprint: Option<&str>) -> String {
    let h = if host.contains(':') && !host.starts_with('[') { format!("[{host}]") } else { host.to_string() };
    match fingerprint {
        Some(fp) => format!("hostvane://{h}:{port}?token={token}&fp={fp}"),
        None => format!("hostvane://{h}:{port}?token={token}&tls=0"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_and_cert_round_trip() {
        let dir = std::env::temp_dir().join(format!("hostvane-state-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        ensure_dir(&dir).unwrap();
        assert!(token(&dir, false).is_err());
        let t1 = token(&dir, true).unwrap();
        assert_eq!(t1.len(), 64);
        assert_eq!(token(&dir, true).unwrap(), t1, "token persists");
        let mode = fs::metadata(token_path(&dir)).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);

        let cfg = Config { state_dir: dir.clone(), ..Config::default() };
        let a = tls(&cfg, "testhost", true).unwrap();
        let b = tls(&cfg, "testhost", false).unwrap();
        assert_eq!(a.fingerprint, b.fingerprint, "certificate persists");
        assert!(a.fingerprint.starts_with("sha256:") && a.fingerprint.len() == 7 + 64);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn pairing_strings() {
        assert_eq!(
            pairing_string("10.0.0.2", 9640, "tok", Some("sha256:ab")),
            "hostvane://10.0.0.2:9640?token=tok&fp=sha256:ab"
        );
        assert_eq!(pairing_string("::1", 9640, "tok", None), "hostvane://[::1]:9640?token=tok&tls=0");
    }
}
