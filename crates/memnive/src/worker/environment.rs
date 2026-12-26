use crate::{
    keys::MemoryKeyStore,
    platform::{PlatformPaths, environment},
};
use memnive_core::{EnvironmentId, EnvironmentInfo};
use sha2::{Digest, Sha256};
use std::io;

pub(super) struct LocalEnvironment {
    pub id: EnvironmentId,
    pub info: EnvironmentInfo,
}

impl LocalEnvironment {
    pub fn detect(paths: &PlatformPaths) -> io::Result<Self> {
        Ok(Self {
            id: id(paths, environment::machine_id())?,
            info: EnvironmentInfo {
                name: field(environment::hostname().as_deref()),
                os: environment::OS.into(),
                os_version: field(environment::version().as_deref()),
            },
        })
    }
}

// Without a readable machine ID, a random seed kept with the keys stands in for it.
fn id(paths: &PlatformPaths, machine_id: Option<Vec<u8>>) -> io::Result<EnvironmentId> {
    Ok(match machine_id {
        Some(bytes) if !bytes.is_empty() => fingerprint(&bytes),
        _ => fingerprint(&MemoryKeyStore::for_home(&paths.home)?.environment_seed()?),
    })
}

fn field(value: Option<&str>) -> String {
    value
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.contains('\0'))
        .unwrap_or("unknown")
        .chars()
        .take(64)
        .collect()
}

fn fingerprint(machine_id: &[u8]) -> EnvironmentId {
    let hash = Sha256::new()
        .chain_update(b"memnive/environment/v1\0")
        .chain_update(machine_id)
        .finalize();
    let mut bytes: [u8; 16] = hash[..16].try_into().expect("16 digest bytes");
    bytes[6] = (bytes[6] & 0x0f) | 0x80;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    EnvironmentId::from_bytes(bytes)
}

#[cfg(test)]
pub(super) fn register_test_device(
    core: &memnive_core::Core,
    home: &std::path::Path,
) -> EnvironmentId {
    let local = LocalEnvironment::detect(&PlatformPaths::for_home(home).unwrap()).unwrap();
    core.register_environment(local.id, &local.info, &memnive_core::Cancel::new())
        .unwrap();
    local.id
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fingerprint_is_stable_and_machine_specific() {
        assert_eq!(fingerprint(b"one"), fingerprint(b"one"));
        assert_ne!(fingerprint(b"one"), fingerprint(b"two"));
        assert_eq!(fingerprint(b"one").as_bytes()[6] >> 4, 8);
    }

    // Linux containers may lack a machine ID, so only these platforms must have one.
    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn this_platform_reads_its_machine_id() {
        let id = environment::machine_id().expect("machine ID");
        assert!(!id.is_empty());
        // The messages leave out the GUID, which identifies the machine.
        #[cfg(windows)]
        assert!(
            String::from_utf8(id).is_ok_and(|guid| uuid::Uuid::parse_str(&guid)
                .is_ok_and(|parsed| parsed.hyphenated().to_string() == guid)),
            "MachineGuid must be a lowercase hyphenated GUID"
        );
    }

    #[test]
    fn a_machine_id_is_used_without_creating_a_seed() {
        let home = tempfile::tempdir().unwrap();
        let paths = PlatformPaths::for_home(home.path()).unwrap();
        let machine = id(&paths, Some(b"machine".to_vec())).unwrap();
        assert_eq!(machine, fingerprint(b"machine"));
        assert!(!paths.root.join("keys").join("environment.seed").exists());
    }

    #[test]
    fn without_a_machine_id_one_seed_is_created_and_reused() {
        let home = tempfile::tempdir().unwrap();
        let paths = PlatformPaths::for_home(home.path()).unwrap();
        let first = id(&paths, None).unwrap();
        assert_eq!(id(&paths, Some(Vec::new())).unwrap(), first);
        let seed = std::fs::read(paths.root.join("keys").join("environment.seed")).unwrap();
        assert_eq!(first, fingerprint(&seed));
    }
}
