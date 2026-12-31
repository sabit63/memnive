//! Existing on-disk HMAC keys. Creation is an explicit host/setup action.
use crate::platform::{
    PlatformPaths, ensure_private_directory, read_private_file, validate_private_directory,
};
use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;
use std::{
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

pub const REDACTION_KEY: &str = "memnive/redaction/v1";
pub const FINGERPRINT_KEY: &str = "memnive/payload-fingerprint/v1";

// UUIDv8 namespace for explicit hookless remember retries. The Worker also
// receives ordinary transport-derived conversation UUIDs over the relay.
pub(crate) const REMEMBER_RETRY_PREFIX: &[u8; 4] = b"MRV1";

pub struct MemoryKeyStore {
    root: PathBuf,
}
impl MemoryKeyStore {
    pub fn for_home(home: impl AsRef<Path>) -> io::Result<Self> {
        Ok(Self {
            root: PlatformPaths::for_home(home.as_ref())?.root,
        })
    }
    fn path(&self, name: &str) -> io::Result<PathBuf> {
        if !(name == REDACTION_KEY || name == FINGERPRINT_KEY)
            || name.len() > 256
            || !name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"/_-".contains(&b))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Invalid memory key name",
            ));
        }
        Ok(self.root.join("keys").join(format!(
            "{}.key",
            crate::encoding::sha256_hex(name.as_bytes())
        )))
    }
    pub fn read(&self, name: &str) -> io::Result<Option<[u8; 32]>> {
        self.read_bytes(&self.path(name)?)
    }
    fn read_bytes<const N: usize>(&self, path: &Path) -> io::Result<Option<[u8; N]>> {
        let read = || {
            validate_private_directory(&self.root)?;
            validate_private_directory(&self.root.join("keys"))?;
            let mut file = read_private_file(path)?;
            if file.metadata()?.len() != N as u64 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Invalid memory key file",
                ));
            }
            let mut bytes = [0; N];
            file.read_exact(&mut bytes)?;
            let mut end = [0];
            if file.read(&mut end)? != 0 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Invalid memory key file",
                ));
            }
            Ok(bytes)
        };
        match read() {
            Ok(bytes) => Ok(Some(bytes)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }
    /// Publish a complete key without replacing an existing key, including when
    /// another process races setup. Returns true only for a newly created key.
    pub fn create(&self, name: &str, value: &[u8; 32]) -> io::Result<bool> {
        self.create_bytes(&self.path(name)?, value)
    }
    fn create_bytes<const N: usize>(&self, path: &Path, value: &[u8; N]) -> io::Result<bool> {
        if self.read_bytes::<N>(path)?.is_some() {
            return Ok(false);
        }
        ensure_private_directory(&self.root)?;
        ensure_private_directory(&self.root.join("keys"))?;
        let mut temporary =
            tempfile::NamedTempFile::new_in(crate::platform::long_path(&self.root.join("keys"))?)?;
        // Windows removes inherited ACL entries before secret bytes are written.
        crate::platform::open_private_file(temporary.path(), false)?;
        temporary.write_all(value)?;
        temporary.as_file().sync_all()?;
        match temporary.persist_noclobber(crate::platform::long_path(path)?) {
            Ok(_) => {
                #[cfg(unix)]
                std::fs::File::open(self.root.join("keys"))?.sync_all()?;
                Ok(true)
            }
            Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {
                self.read_bytes::<N>(path)?
                    .ok_or_else(|| io::Error::other("Raced memory key is missing"))?;
                Ok(false)
            }
            Err(error) => Err(error.error),
        }
    }
    pub(crate) fn environment_seed(&self) -> io::Result<[u8; 16]> {
        let path = self.root.join("keys/environment.seed");
        if let Some(seed) = self.read_bytes(&path)? {
            return Ok(seed);
        }
        let mut seed = [0; 16];
        getrandom::fill(&mut seed).map_err(io::Error::other)?;
        if self.create_bytes(&path, &seed)? {
            return Ok(seed);
        }
        self.read_bytes(&path)?
            .ok_or_else(|| io::Error::other("Environment seed is missing"))
    }
    /// Whether setup has created both base keys.
    pub fn base_keys_present(&self) -> io::Result<bool> {
        for name in [REDACTION_KEY, FINGERPRINT_KEY] {
            if self.read(name)?.is_none() {
                return Ok(false);
            }
        }
        Ok(true)
    }
    /// Explicit initialization for a new installation or an embedding host.
    /// Existing invalid keys are rejected and are never silently regenerated.
    pub fn ensure_base_keys(&self) -> io::Result<()> {
        for name in [REDACTION_KEY, FINGERPRINT_KEY] {
            if self.read(name)?.is_none() {
                let mut secret = [0; 32];
                getrandom::fill(&mut secret).map_err(io::Error::other)?;
                self.create(name, &secret)?;
            }
        }
        Ok(())
    }
    pub(crate) fn digest(&self, name: &str, bytes: &[u8]) -> io::Result<[u8; 32]> {
        let key = self
            .read(name)?
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Memory key is unavailable"))?;
        Ok(digest(&key, name, bytes))
    }
}
pub(crate) fn digest(key: &[u8; 32], reference: &str, bytes: &[u8]) -> [u8; 32] {
    mac(key, reference, bytes).finalize().into_bytes().into()
}

pub(crate) fn verify(key: &[u8; 32], reference: &str, bytes: &[u8], tag: &[u8]) -> bool {
    mac(key, reference, bytes).verify_slice(tag).is_ok()
}

fn mac(key: &[u8; 32], reference: &str, bytes: &[u8]) -> Hmac<Sha256> {
    let mut derive = Hmac::<Sha256>::new_from_slice(key).expect("HMAC accepts fixed key");
    derive.update(b"memnive-renew-hmac-v1\0");
    derive.update(reference.as_bytes());
    let derived = derive.finalize().into_bytes();
    let mut mac = Hmac::<Sha256>::new_from_slice(&derived).expect("HMAC accepts fixed key");
    mac.update(bytes);
    mac
}
