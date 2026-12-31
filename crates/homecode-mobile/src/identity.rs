use std::fs;
use std::path::{Path, PathBuf};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use openssl::asn1::Asn1Time;
use openssl::bn::{BigNum, MsbOption};
use openssl::ec::{EcGroup, EcKey};
use openssl::hash::MessageDigest;
use openssl::nid::Nid;
use openssl::pkey::PKey;
use openssl::x509::extension::{
    BasicConstraints, ExtendedKeyUsage, KeyUsage, SubjectAlternativeName,
};
use openssl::x509::{X509, X509NameBuilder};
use sha2::{Digest, Sha256};

use crate::settings::write_private;

#[derive(Debug, Clone)]
pub struct HostIdentity {
    pub server_id: String,
    pub cert_der: Vec<u8>,
    pub key_der: Vec<u8>,
    pub cert_pin_sha256: String,
    pub spki_sha256_pin: String,
    pub public_key_spki_base64: String,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct HostMeta {
    server_id: String,
    created_at_ms: i64,
}

impl HostIdentity {
    pub fn load_or_create(state_dir: &Path, server_name: &str) -> Result<Self, String> {
        fs::create_dir_all(state_dir).map_err(|e| format!("create state dir: {e}"))?;
        let cert_path = state_dir.join("mobile-host-cert.der");
        let key_path = state_dir.join("mobile-host-key.der");
        let meta_path = state_dir.join("mobile-host-identity.json");
        if cert_path.is_file() && key_path.is_file() && meta_path.is_file() {
            let cert = fs::read(&cert_path).map_err(|e| format!("read host cert: {e}"))?;
            let key = fs::read(&key_path).map_err(|e| format!("read host key: {e}"))?;
            let meta: HostMeta = serde_json::from_slice(
                &fs::read(&meta_path).map_err(|e| format!("read host identity meta: {e}"))?,
            )
            .map_err(|e| format!("parse host identity meta: {e}"))?;
            return Self::from_der(meta.server_id, cert, key, server_name);
        }
        let (cert, key, spki) = generate_self_signed(server_name)?;
        let server_id = {
            let mut h = Sha256::new();
            h.update(b"homecode-host-id-v1");
            h.update(&spki);
            let digest = h.finalize();
            format!("host_{}", hex(&digest[..10]))
        };
        let meta = HostMeta {
            server_id: server_id.clone(),
            created_at_ms: chrono::Utc::now().timestamp_millis(),
        };
        write_private(&key_path, &key)?;
        write_private(&cert_path, &cert)?;
        write_private(
            &meta_path,
            serde_json::to_string_pretty(&meta)
                .map_err(|e| e.to_string())?
                .as_bytes(),
        )?;
        Self::from_der(server_id, cert, key, server_name)
    }

    fn from_der(
        server_id: String,
        cert_der: Vec<u8>,
        key_der: Vec<u8>,
        _server_name: &str,
    ) -> Result<Self, String> {
        let cert = X509::from_der(&cert_der).map_err(|e| format!("parse host certificate: {e}"))?;
        let pubkey = cert
            .public_key()
            .map_err(|e| format!("read host certificate key: {e}"))?;
        let spki_der = pubkey
            .public_key_to_der()
            .map_err(|e| format!("encode host public key: {e}"))?;
        let digest = Sha256::digest(&spki_der);
        let b64 = STANDARD.encode(digest);
        let pin = format!("sha256/{b64}");
        Ok(Self {
            server_id,
            cert_der,
            key_der,
            cert_pin_sha256: pin.clone(),
            spki_sha256_pin: pin,
            public_key_spki_base64: STANDARD.encode(&spki_der),
        })
    }

    pub fn cert_path(state_dir: &Path) -> PathBuf {
        state_dir.join("mobile-host-cert.der")
    }
}

type GeneratedIdentity = (Vec<u8>, Vec<u8>, Vec<u8>);

fn generate_self_signed(server_name: &str) -> Result<GeneratedIdentity, String> {
    let group = EcGroup::from_curve_name(Nid::X9_62_PRIME256V1)
        .map_err(|e| format!("create P-256 group: {e}"))?;
    let ec = EcKey::generate(&group).map_err(|e| format!("generate host key: {e}"))?;
    let pkey = PKey::from_ec_key(ec).map_err(|e| format!("wrap host key: {e}"))?;

    let mut name = X509NameBuilder::new().map_err(|e| e.to_string())?;
    name.append_entry_by_text("CN", server_name)
        .map_err(|e| e.to_string())?;
    name.append_entry_by_text("O", "HomeCode")
        .map_err(|e| e.to_string())?;
    let name = name.build();

    let mut serial = BigNum::new().map_err(|e| e.to_string())?;
    serial
        .rand(127, MsbOption::MAYBE_ZERO, false)
        .map_err(|e| e.to_string())?;
    let serial = serial.to_asn1_integer().map_err(|e| e.to_string())?;

    let mut builder = X509::builder().map_err(|e| e.to_string())?;
    builder.set_version(2).map_err(|e| e.to_string())?;
    builder
        .set_serial_number(&serial)
        .map_err(|e| e.to_string())?;
    builder.set_subject_name(&name).map_err(|e| e.to_string())?;
    builder.set_issuer_name(&name).map_err(|e| e.to_string())?;
    builder.set_pubkey(&pkey).map_err(|e| e.to_string())?;
    let not_before = Asn1Time::days_from_now(0).map_err(|e| e.to_string())?;
    let not_after = Asn1Time::days_from_now(3650).map_err(|e| e.to_string())?;
    builder
        .set_not_before(&not_before)
        .map_err(|e| e.to_string())?;
    builder
        .set_not_after(&not_after)
        .map_err(|e| e.to_string())?;

    builder
        .append_extension(
            BasicConstraints::new()
                .critical()
                .ca()
                .build()
                .map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;
    builder
        .append_extension(
            KeyUsage::new()
                .digital_signature()
                .key_encipherment()
                .build()
                .map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;
    builder
        .append_extension(
            ExtendedKeyUsage::new()
                .server_auth()
                .build()
                .map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;
    let hostname = hostname();
    let mut san = SubjectAlternativeName::new();
    san.dns("localhost");
    if !hostname.is_empty() {
        san.dns(&hostname);
    }
    san.ip("127.0.0.1").ip("::1");
    let san = san
        .build(&builder.x509v3_context(None, None))
        .map_err(|e| e.to_string())?;
    builder.append_extension(san).map_err(|e| e.to_string())?;

    builder
        .sign(&pkey, MessageDigest::sha256())
        .map_err(|e| format!("sign host certificate: {e}"))?;
    let cert = builder.build();
    let cert_der = cert.to_der().map_err(|e| e.to_string())?;
    let key_der = pkey
        .private_key_to_pkcs8()
        .map_err(|e| format!("encode host key: {e}"))?;
    let spki_der = pkey
        .public_key_to_der()
        .map_err(|e| format!("encode host public key: {e}"))?;
    Ok((cert_der, key_der.to_vec(), spki_der))
}

fn hostname() -> String {
    std::env::var("HOSTNAME")
        .ok()
        .filter(|s| !s.is_empty() && s.len() < 200)
        .or_else(|| {
            fs::read_to_string("/etc/hostname")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_default()
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}
