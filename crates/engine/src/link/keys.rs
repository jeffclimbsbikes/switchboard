//! This engine's own key. Whoever holds it is this switchboard, so its file is refused when others can read it.

use std::fs::{DirBuilder, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use anyhow::{Context, bail, ensure};
use rcgen::{CertificateParams, DistinguishedName, DnType, KeyPair, PKCS_ECDSA_P256_SHA256};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::server::ParsedCertificate;
use sha2::{Digest, Sha256};

const KEY_LIMIT: u64 = 16 * 1024;

/// SHA-256 of a certificate's SubjectPublicKeyInfo: the only identity either side has.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct KeyHash([u8; 32]);

impl KeyHash {
    /// Reads the key with the parser that also checks the handshake signature, so both mean the same key.
    pub fn of(certificate: &CertificateDer<'_>) -> Result<Self, rustls::Error> {
        let spki = ParsedCertificate::try_from(certificate)?.subject_public_key_info();
        Ok(Self(Sha256::digest(spki.as_ref()).into()))
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    pub fn parse(hex: &str) -> Option<Self> {
        if hex.len() != 64 || !hex.is_ascii() {
            return None;
        }
        let mut out = [0; 32];
        for (i, byte) in out.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok()?;
        }
        Some(Self(out))
    }
}

impl std::fmt::Display for KeyHash {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.iter().try_for_each(|b| write!(f, "{b:02x}"))
    }
}

impl std::fmt::Debug for KeyHash {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "KeyHash({self})")
    }
}

pub struct Identity {
    key: Vec<u8>,
    certificate: CertificateDer<'static>,
    hash: KeyHash,
}

impl Identity {
    fn new(pair: &KeyPair) -> anyhow::Result<Self> {
        let mut params = CertificateParams::new(Vec::new())?;
        let mut name = DistinguishedName::new();
        name.push(DnType::CommonName, "switchboard");
        params.distinguished_name = name;
        let certificate = params.self_signed(pair)?.der().clone();
        Ok(Self {
            key: pair.serialize_der(),
            hash: KeyHash::of(&certificate)?,
            certificate,
        })
    }

    /// A key that lives only in memory.
    pub fn generate() -> anyhow::Result<Self> {
        Self::new(&KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)?)
    }

    pub fn load_or_create(dir: &Path) -> anyhow::Result<Self> {
        private_dir(dir)?;
        let file = dir.join("key.pem");
        match read_private(&file) {
            Ok(Some(pem)) => {
                let pair = KeyPair::from_pem(&pem)
                    .with_context(|| format!("{} does not hold a key", file.display()))?;
                ensure!(
                    pair.is_compatible(&PKCS_ECDSA_P256_SHA256),
                    "{} is not an ECDSA P-256 key",
                    file.display()
                );
                Self::new(&pair)
            }
            Ok(None) => {
                let pair = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)?;
                write_private(&file, pair.serialize_pem().as_bytes())?;
                Self::new(&pair)
            }
            Err(e) => Err(e),
        }
    }

    pub fn hash(&self) -> KeyHash {
        self.hash
    }

    pub fn certificate(&self) -> CertificateDer<'static> {
        self.certificate.clone()
    }

    pub fn key(&self) -> PrivateKeyDer<'static> {
        PrivatePkcs8KeyDer::from(self.key.clone()).into()
    }
}

/// The identity in `dir`, made the first time something needs it.
pub struct Keys {
    dir: PathBuf,
    identity: OnceLock<Arc<Identity>>,
}

impl Keys {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            identity: OnceLock::new(),
        }
    }

    pub fn get(&self) -> anyhow::Result<Arc<Identity>> {
        if let Some(identity) = self.identity.get() {
            return Ok(identity.clone());
        }
        let made = Arc::new(Identity::load_or_create(&self.dir)?);
        Ok(self.identity.get_or_init(|| made).clone())
    }
}

/// Creates `dir` for this account only, or checks that it is.
pub fn private_dir(dir: &Path) -> anyhow::Result<()> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .with_context(|| format!("cannot create {}", dir.display()))?;
    let meta = std::fs::symlink_metadata(dir)?;
    ensure!(meta.is_dir(), "{} is not a folder", dir.display());
    only_ours(dir, &meta, "700")
}

fn only_ours(path: &Path, meta: &std::fs::Metadata, mode: &str) -> anyhow::Result<()> {
    if meta.uid() != rustix::process::geteuid().as_raw() {
        bail!("{} belongs to another account", path.display());
    }
    if meta.permissions().mode() & 0o077 != 0 {
        bail!(
            "other accounts can use {0}; run chmod {mode} {0} if nobody has copied it, else delete it and pair again",
            path.display()
        );
    }
    Ok(())
}

fn read_private(file: &Path) -> anyhow::Result<Option<String>> {
    let nofollow = rustix::fs::OFlags::NOFOLLOW.bits() as i32;
    let opened = OpenOptions::new()
        .read(true)
        .custom_flags(nofollow)
        .open(file);
    let handle = match opened {
        Ok(handle) => handle,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("cannot read {}", file.display())),
    };
    let meta = handle.metadata()?;
    ensure!(meta.is_file(), "{} is not a file", file.display());
    only_ours(file, &meta, "600")?;
    let mut pem = String::new();
    handle.take(KEY_LIMIT).read_to_string(&mut pem)?;
    Ok(Some(pem))
}

/// Replaces `file` in one step with one only this account can read.
pub fn write_private(file: &Path, content: &[u8]) -> anyhow::Result<()> {
    let temporary = file.with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
    let write = || -> std::io::Result<()> {
        let mut out = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)?;
        out.write_all(content)?;
        out.sync_all()?;
        std::fs::rename(&temporary, file)?;
        if let Some(dir) = file.parent() {
            File::open(dir)?.sync_all()?;
        }
        Ok(())
    };
    write()
        .inspect_err(|_| drop(std::fs::remove_file(&temporary)))
        .with_context(|| format!("cannot write {}", file.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mode(path: &Path) -> u32 {
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn keeps_the_same_identity_and_only_for_this_account() {
        let state = tempfile::tempdir().unwrap();
        let dir = state.path().join("link");
        let first = Identity::load_or_create(&dir).unwrap();
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(mode(&dir.join("key.pem")), 0o600);
        assert_eq!(Identity::load_or_create(&dir).unwrap().hash(), first.hash());
        assert_eq!(
            KeyHash::parse(&first.hash().to_string()),
            Some(first.hash())
        );
        assert_ne!(Identity::generate().unwrap().hash(), first.hash());
    }

    #[test]
    fn refuses_a_key_that_others_could_have_read() {
        let state = tempfile::tempdir().unwrap();
        let dir = state.path().join("link");
        Identity::load_or_create(&dir).unwrap();
        let key = dir.join("key.pem");
        std::fs::set_permissions(&key, PermissionsExt::from_mode(0o640)).unwrap();
        let error = Identity::load_or_create(&dir).err().unwrap().to_string();
        assert!(error.contains("other accounts can use"), "{error}");
        std::fs::set_permissions(&key, PermissionsExt::from_mode(0o600)).unwrap();
        std::fs::set_permissions(&dir, PermissionsExt::from_mode(0o755)).unwrap();
        assert!(Identity::load_or_create(&dir).is_err());
    }

    #[test]
    fn a_broken_key_file_is_an_error_and_stays() {
        let state = tempfile::tempdir().unwrap();
        let dir = state.path().join("link");
        private_dir(&dir).unwrap();
        write_private(&dir.join("key.pem"), b"not a key").unwrap();
        assert!(Identity::load_or_create(&dir).is_err());
        assert_eq!(std::fs::read(dir.join("key.pem")).unwrap(), b"not a key");
    }
}
