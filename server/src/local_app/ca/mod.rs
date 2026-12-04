//! Installs and manages the local certificate authority.
use std::{fs, io::Write, path::PathBuf};

#[cfg(target_os = "macos")]
use std::process::Command;

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

use rcgen::{
    BasicConstraints, CertificateParams, DistinguishedName, DnType, IsCa, Issuer, KeyPair,
    KeyUsagePurpose, RsaKeySize, PKCS_RSA_SHA256,
};
#[cfg(target_os = "macos")]
use sha1::{Digest, Sha1};
use time::{Duration, OffsetDateTime};
use x509_parser::prelude::FromDer;

use crate::{Error, Result};

use super::CaState;

#[derive(Clone)]
pub struct CaManager {
    dir: PathBuf,
}

enum LocalCa {
    Missing,
    Invalid,
    Valid(String),
}

pub struct LoadedCa {
    pub issuer: Issuer<'static, KeyPair>,
}

impl CaManager {
    pub(super) fn at(dir: PathBuf) -> Self {
        Self { dir }
    }

    fn cert_path(&self) -> PathBuf {
        self.dir.join("ca.crt")
    }
    fn key_path(&self) -> PathBuf {
        self.dir.join("ca.key")
    }

    pub fn state(&self) -> Result<CaState> {
        match self.local_files()? {
            LocalCa::Missing => Ok(CaState::Missing),
            LocalCa::Invalid => Ok(CaState::Invalid),
            LocalCa::Valid(cert) => Ok(if is_installed(&cert)? {
                CaState::Ready
            } else {
                CaState::Untrusted
            }),
        }
    }

    // Only bytes that were successfully read may be classified as invalid
    // content. Permission/transient I/O errors must never authorize replacement.
    fn local_files(&self) -> Result<LocalCa> {
        let cert = read_ca_file(&self.cert_path())?;
        let key = read_ca_file(&self.key_path())?;
        match (cert, key) {
            (None, None) => {
                match fs::read_dir(&self.dir) {
                    Ok(mut entries) => {
                        if entries.next().transpose()?.is_some() {
                            return Ok(LocalCa::Invalid);
                        }
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => {
                        return Err(Error::Config(format!(
                            "read CA directory {}: {error}",
                            self.dir.display()
                        )))
                    }
                }
                // A previous directory without a current pair can be an
                // interrupted rebuild, never an unconfirmed first-time setup.
                let parent = self
                    .dir
                    .parent()
                    .ok_or_else(|| Error::Config("CA directory must have a parent".into()))?;
                match fs::read_dir(parent) {
                    Ok(entries) => {
                        for entry in entries {
                            if entry?
                                .file_name()
                                .to_string_lossy()
                                .starts_with("ca.previous-")
                            {
                                return Ok(LocalCa::Invalid);
                            }
                        }
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => {
                        return Err(Error::Config(format!(
                            "read CA parent directory {}: {error}",
                            parent.display()
                        )))
                    }
                }
                Ok(LocalCa::Missing)
            }
            (Some(cert), Some(key)) => {
                let (Ok(cert), Ok(key)) = (String::from_utf8(cert), String::from_utf8(key)) else {
                    return Ok(LocalCa::Invalid);
                };
                if parse_issuer(&cert, &key).is_err() {
                    Ok(LocalCa::Invalid)
                } else {
                    Ok(LocalCa::Valid(cert))
                }
            }
            _ => Ok(LocalCa::Invalid),
        }
    }

    pub fn load(&self) -> Result<LoadedCa> {
        let cert = fs::read_to_string(self.cert_path())?;
        let key = fs::read_to_string(self.key_path())?;
        Ok(LoadedCa {
            issuer: parse_issuer(&cert, &key)?,
        })
    }

    pub fn install_command(&self) -> Option<String> {
        let path = self.cert_path().to_string_lossy().replace('\'', "'\\''");
        match std::env::consts::OS {
            "macos" => dirs::home_dir().map(|_| {
                format!(
                    "sudo security add-trusted-cert -d -r trustRoot -p ssl -k /Library/Keychains/System.keychain '{}'",
                    path
                )
            }),
            "linux" => {
                let anchor = linux_anchor_file();
                Some(format!(
                    "sudo cp '{}' '{}' && sudo {}",
                    path,
                    anchor.display(),
                    linux_refresh_command()
                ))
            }
            _ => None,
        }
    }

    pub fn initialize_local(&self) -> Result<()> {
        match self.state()? {
            CaState::Invalid => {
                return Err(Error::Config("CA files are incomplete or invalid".into()))
            }
            CaState::Error => {
                return Err(Error::Config(
                    "CA status check failed; retry it before initializing".into(),
                ))
            }
            CaState::Ready => return Ok(()),
            CaState::Missing => self.generate()?,
            CaState::Untrusted => {}
        }
        Ok(())
    }

    /// Rebuild only after user confirmation. Retain the entire previous
    /// directory and roll it back if the new pair cannot be published.
    pub(super) fn rebuild(&self, confirmed: bool) -> Result<()> {
        self.rebuild_with_generation(confirmed, Self::generate)
    }

    // Keep only the generation call injectable: tests use real temporary files
    // to exercise publication and rollback failures after the real archive step.
    fn rebuild_with_generation(
        &self,
        confirmed: bool,
        generate: impl FnOnce(&Self) -> Result<()>,
    ) -> Result<()> {
        if !confirmed {
            return Err(Error::Config(
                "CA rebuild requires explicit confirmation".into(),
            ));
        }
        match self.local_files()? {
            LocalCa::Invalid => {}
            LocalCa::Missing => {
                return Err(Error::Config("CA is missing; initialize it instead of rebuilding".into()))
            }
            LocalCa::Valid(_) => {
                return Err(Error::Config(
                    "CA files are valid; retry the status check or repair system trust instead of rebuilding".into(),
                ))
            }
        }
        let archived = self
            .dir
            .with_file_name(format!("ca.previous-{}", uuid::Uuid::new_v4()));
        let had_previous = match fs::rename(&self.dir, &archived) {
            Ok(()) => true,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
            Err(error) => return Err(error.into()),
        };
        if let Err(error) = generate(self) {
            if had_previous {
                if let Err(rollback) = fs::rename(&archived, &self.dir) {
                    return Err(Error::Config(format!(
                        "CA rebuild failed: {error}; rollback {} to {} failed: {rollback}; previous CA retained at {}",
                        archived.display(), self.dir.display(), archived.display()
                    )));
                }
            }
            return Err(error);
        }
        Ok(())
    }

    fn generate(&self) -> Result<()> {
        let key = KeyPair::generate_rsa_for(&PKCS_RSA_SHA256, RsaKeySize::_3072)
            .map_err(|error| Error::Config(format!("generate CA key: {error}")))?;
        let mut params = CertificateParams::new(Vec::<String>::new())
            .map_err(|error| Error::Config(format!("create CA parameters: {error}")))?;
        let mut name = DistinguishedName::new();
        name.push(DnType::CommonName, "Cursor BYOK Local CA");
        name.push(DnType::OrganizationName, "Cursor BYOK");
        params.distinguished_name = name;
        params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
        params.key_usages = vec![
            KeyUsagePurpose::DigitalSignature,
            KeyUsagePurpose::KeyCertSign,
            KeyUsagePurpose::CrlSign,
        ];
        params.not_before = OffsetDateTime::now_utc() - Duration::minutes(5);
        params.not_after = OffsetDateTime::now_utc() + Duration::days(3652);
        let cert = params
            .self_signed(&key)
            .map_err(|error| Error::Config(format!("generate CA certificate: {error}")))?;
        let parent = self
            .dir
            .parent()
            .ok_or_else(|| Error::Config("CA directory must have a parent".into()))?;
        fs::create_dir_all(parent)?;
        let staged = parent.join(format!(".ca-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&staged)?;
        let result = (|| -> Result<()> {
            #[cfg(unix)]
            fs::set_permissions(&staged, fs::Permissions::from_mode(0o700))?;
            write_new(
                &staged.join("ca.key"),
                key.serialize_pem().as_bytes(),
                0o600,
            )?;
            write_new(&staged.join("ca.crt"), cert.pem().as_bytes(), 0o644)?;
            // Generation is only used for Missing. Refuse to replace a directory
            // with any existing contents; a concurrent generation wins intact.
            match fs::remove_dir(&self.dir) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
            fs::rename(&staged, &self.dir)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_dir_all(&staged);
        }
        result
    }
}

#[cfg(test)]
#[path = "../../tests/unit/local_app/ca/rebuild.rs"]
mod rebuild_tests;

fn read_ca_file(path: &std::path::Path) -> Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(Error::Config(format!(
            "read CA file {}: {error}",
            path.display()
        ))),
    }
}

fn parse_issuer(cert: &str, key: &str) -> Result<Issuer<'static, KeyPair>> {
    let key =
        KeyPair::from_pem(key).map_err(|error| Error::Config(format!("parse CA key: {error}")))?;
    let pem = pem::parse(cert).map_err(|error| Error::Config(format!("parse CA PEM: {error}")))?;
    let (_, parsed) = x509_parser::certificate::X509Certificate::from_der(pem.contents())
        .map_err(|error| Error::Config(format!("parse CA X.509 certificate: {error}")))?;
    if parsed.public_key().subject_public_key.data.as_ref() != key.public_key_raw() {
        return Err(Error::Config(
            "CA certificate and private key do not match".into(),
        ));
    }
    if !parsed.validity().is_valid() {
        return Err(Error::Config(
            "CA certificate is outside its validity period".into(),
        ));
    }
    if !parsed
        .basic_constraints()
        .map_err(|error| Error::Config(format!("read CA constraints: {error}")))?
        .is_some_and(|constraints| constraints.value.ca)
    {
        return Err(Error::Config("certificate is not a CA".into()));
    }
    Issuer::from_ca_cert_pem(cert, key)
        .map_err(|error| Error::Config(format!("parse CA certificate: {error}")))
}

fn write_new(path: &std::path::Path, data: &[u8], _mode: u32) -> Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(_mode);
    }
    let mut file = options.open(path)?;
    file.write_all(data)?;
    file.sync_all()?;
    Ok(())
}

#[cfg(target_os = "macos")]
fn fingerprint(cert: &str) -> Result<String> {
    let pem = pem::parse(cert).map_err(|error| Error::Config(format!("parse CA PEM: {error}")))?;
    Ok(hex::encode_upper(Sha1::digest(pem.contents())))
}

#[cfg(target_os = "macos")]
fn is_installed(cert: &str) -> Result<bool> {
    let fingerprint = fingerprint(cert)?;
    for keychain in ["login.keychain-db", "/Library/Keychains/System.keychain"] {
        let output = Command::new("security")
            .args(["find-certificate", "-a", "-Z", keychain])
            .output()?;
        if output.status.success() && String::from_utf8_lossy(&output.stdout).contains(&fingerprint)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(not(target_os = "macos"))]
fn is_installed(cert: &str) -> Result<bool> {
    match fs::read_to_string(linux_anchor_file()) {
        Ok(installed) => Ok(installed.trim() == cert.trim()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

const LINUX_ANCHOR_NAME: &str = "cursor-byok-local-ca.crt";

fn linux_anchor_file() -> PathBuf {
    if PathBuf::from("/etc/pki/ca-trust/source/anchors").is_dir() {
        PathBuf::from("/etc/pki/ca-trust/source/anchors").join(LINUX_ANCHOR_NAME)
    } else if PathBuf::from("/etc/ca-certificates/trust-source/anchors").is_dir() {
        PathBuf::from("/etc/ca-certificates/trust-source/anchors").join(LINUX_ANCHOR_NAME)
    } else {
        PathBuf::from("/usr/local/share/ca-certificates").join(LINUX_ANCHOR_NAME)
    }
}

fn linux_refresh_command() -> &'static str {
    match linux_anchor_file().parent().and_then(|dir| dir.to_str()) {
        Some("/usr/local/share/ca-certificates") => "update-ca-certificates",
        _ => "update-ca-trust extract",
    }
}
