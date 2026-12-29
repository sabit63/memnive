use super::{LocalEnvironment, client};
use crate::platform::{self, PlatformPaths};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    io::{self, Read},
    path::Path,
};

const FILE: &str = "worker.v1.json";

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Upstream {
    pub host: String,
    pub port: u16,
    pub registration_id: String,
    pub token: String,
    pub database_id: Option<uuid::Uuid>,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Settings {
    schema_version: u8,
    #[serde(default)]
    offline: bool,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub(in crate::worker) listen_port: Option<u16>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub(super) upstream: Option<Upstream>,
}

// An explicit null must not silently switch an invalid configuration to standalone.
fn present<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    de: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(de).map(Some)
}

pub(super) fn load<T: DeserializeOwned>(root: &Path, name: &str) -> io::Result<Option<T>> {
    Ok(load_file(root, name)?.map(|loaded| loaded.data))
}

struct Loaded<T> {
    data: T,
    file: std::fs::File,
    bytes: Vec<u8>,
}

fn load_file<T: DeserializeOwned>(root: &Path, name: &str) -> io::Result<Option<Loaded<T>>> {
    let path = root.join(name);
    let file = match platform::read_private_file(&path) {
        Ok(file) => file,
        Err(e)
            if e.kind() == io::ErrorKind::NotFound
                && path
                    .symlink_metadata()
                    .is_err_and(|e| e.kind() == io::ErrorKind::NotFound) =>
        {
            return Ok(None);
        }
        Err(e) => return Err(io::Error::other(format!("Cannot read {name}: {e}"))),
    };
    platform::validate_private_directory(root)?;
    let mut bytes = Vec::new();
    (&file).take(8 * 1024 * 1024 + 1).read_to_end(&mut bytes)?;
    if bytes.len() <= 8 * 1024 * 1024
        && let Ok(value) = serde_json::from_slice(&bytes)
    {
        return Ok(Some(Loaded {
            data: value,
            file,
            bytes,
        }));
    }
    Err(io::Error::other(format!("Invalid {name}.")))
}

pub(super) fn save(root: &Path, name: &str, data: &impl Serialize) -> io::Result<()> {
    let mut bytes = serde_json::to_vec_pretty(data)?;
    bytes.push(b'\n');
    if bytes.len() > 8 * 1024 * 1024 {
        return Err(io::Error::other("Worker file is too large."));
    }
    platform::config::write_secure(&root.join(name), &bytes)
}

pub(super) fn digest(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn address(host: &str, port: u16) -> io::Result<()> {
    if host.is_empty()
        || host.len() > 253
        || host.contains(['/', '\0'])
        || host.contains(':') && host.parse::<std::net::Ipv6Addr>().is_err()
        || host.contains(char::is_whitespace)
        || port == 0
    {
        return Err(io::Error::other("Invalid Worker host or port."));
    }
    Ok(())
}

impl Settings {
    pub fn lock_remote(paths: &PlatformPaths) -> io::Result<std::fs::File> {
        let path = paths.root.join("remote.lock");
        let file = platform::open_lock_file(&path)?;
        file.try_lock().map_err(io::Error::from)?;
        Ok(file)
    }

    pub fn read(paths: &PlatformPaths) -> io::Result<Option<Self>> {
        Ok(Self::validated(paths)?.map(|loaded| loaded.data))
    }

    /// Hash the settings and the revision of the very same open file.
    pub fn destination(paths: &PlatformPaths) -> io::Result<(Option<Self>, String)> {
        let Some(Loaded {
            data: settings,
            file,
            mut bytes,
        }) = Self::validated(paths)?
        else {
            return Ok((None, crate::encoding::sha256_hex([])));
        };
        let metadata = file.metadata()?;
        serde_json::to_writer(&mut bytes, &metadata.modified()?)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            bytes.extend(metadata.ino().to_le_bytes());
        }
        Ok((Some(settings), crate::encoding::sha256_hex(bytes)))
    }

    #[cfg(feature = "dashboard-client")]
    pub(crate) fn address(&self) -> (Option<&str>, Option<u16>) {
        match &self.upstream {
            Some(u) => (Some(&u.host), Some(u.port)),
            None => (None, self.listen_port),
        }
    }

    fn validated(paths: &PlatformPaths) -> io::Result<Option<Loaded<Self>>> {
        let Some(loaded) = load_file::<Self>(&paths.root, FILE)? else {
            return Ok(None);
        };
        let settings = &loaded.data;
        if settings.listen_port.is_some() && settings.upstream.is_some() {
            return Err(io::Error::other(
                "worker.v1.json cannot specify both listenPort and upstream.",
            ));
        }
        if settings.schema_version != 1
            || (settings.offline && settings.upstream.is_none())
            || settings.listen_port == Some(0)
            || settings.upstream.as_ref().is_some_and(|u| {
                address(&u.host, u.port).is_err()
                    || !digest(&u.token)
                    || !uuid::Uuid::parse_str(&u.registration_id).is_ok_and(|id| {
                        id.get_version_num() == 7 && id.to_string() == u.registration_id
                    })
            })
        {
            return Err(io::Error::other("Invalid worker.v1.json settings."));
        }
        Ok(Some(loaded))
    }

    pub fn registration(&self) -> Option<&str> {
        self.upstream.as_ref().map(|u| u.registration_id.as_str())
    }

    pub fn is_client(&self) -> bool {
        !self.offline && self.upstream.is_some()
    }
    pub fn listen_port(&self) -> Option<u16> {
        self.listen_port
    }

    pub fn is_server(&self) -> bool {
        self.listen_port.is_some()
    }

    pub fn serve(port: u16) -> io::Result<Self> {
        if port == 0 {
            return Err(io::Error::other("Invalid Worker port."));
        }
        Ok(Self {
            schema_version: 1,
            listen_port: Some(port),
            offline: false,
            upstream: None,
        })
    }

    pub async fn join(
        paths: &PlatformPaths,
        host: String,
        port: u16,
        code: String,
    ) -> io::Result<Self> {
        Self::join_with(paths, host, port, code, || Ok(())).await
    }

    pub async fn join_with(
        paths: &PlatformPaths,
        host: String,
        port: u16,
        code: String,
        before_send: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<Self> {
        address(&host, port)?;
        let local = LocalEnvironment::detect(paths)?;
        let environment = super::Environment::from(&local);
        let upstream = client::register(host, port, code, environment, before_send).await?;
        Ok(Self {
            schema_version: 1,
            listen_port: None,
            upstream: Some(upstream),
            offline: true,
        })
    }

    pub fn offline(&self) -> Self {
        Self {
            offline: true,
            ..self.clone()
        }
    }

    pub fn upstream_database_id(&self) -> Option<uuid::Uuid> {
        self.upstream.as_ref()?.database_id
    }

    pub async fn preview_online(&self, paths: &PlatformPaths) -> io::Result<uuid::Uuid> {
        let environment = super::Environment::from(&LocalEnvironment::detect(paths)?);
        let upstream = self.upstream.as_ref().ok_or_else(super::invalid)?;
        let (_, id) = super::capture::initial_policy(upstream, &environment).await?;
        Ok(id)
    }

    pub async fn online(&self, paths: &PlatformPaths) -> io::Result<Self> {
        let mut next = self.clone();
        next.offline = false;
        let environment = super::Environment::from(&LocalEnvironment::detect(paths)?);
        let upstream = next.upstream.as_mut().ok_or_else(super::invalid)?;
        let (policy, id) = super::capture::initial_policy(upstream, &environment).await?;
        upstream.database_id = Some(id);
        crate::capture::Store::for_home(&paths.home)?
            .stage_policy(&upstream.registration_id, &policy)?;
        super::Link::verify(next.clone(), environment, paths.home.clone()).await?;
        Ok(next)
    }

    /// Invalidate before handing control to an older installer. Dropping the
    /// returned rollback action leaves the new identity in place.
    #[cfg(feature = "cli")]
    pub fn rotate_for_downgrade(
        paths: &PlatformPaths,
    ) -> io::Result<Option<impl FnOnce() -> io::Result<()> + '_>> {
        let Some(previous) = load_file::<uuid::Uuid>(&paths.root, DATABASE_ID)? else {
            return Ok(None);
        };
        let bytes = previous.bytes;
        let rotated = uuid::Uuid::new_v4();
        save(&paths.root, DATABASE_ID, &rotated)?;
        sync_root(paths)?;
        Ok(Some(move || {
            if database_id(paths)? != rotated {
                return Err(io::Error::other(
                    "The database identity changed during installation.",
                ));
            }
            platform::config::write_secure(&paths.root.join(DATABASE_ID), &bytes)?;
            sync_root(paths)
        }))
    }

    pub fn invalidate_database_id(paths: &PlatformPaths) -> io::Result<()> {
        if paths.root.join(DATABASE_ID).try_exists()? {
            save(&paths.root, DATABASE_ID, &uuid::Uuid::new_v4())?;
            sync_root(paths)?;
        }
        Ok(())
    }

    pub fn replace(paths: &PlatformPaths, settings: Option<&Self>) -> io::Result<()> {
        if let Some(settings) = settings {
            save(&paths.root, FILE, settings)?;
            return sync_root(paths);
        }
        match std::fs::remove_file(paths.root.join(FILE)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result.and_then(|()| sync_root(paths)),
        }
    }
}

pub(in crate::worker) const DATABASE_ID: &str = "worker-database-id.v1.json";

pub(in crate::worker) fn sync_root(paths: &PlatformPaths) -> io::Result<()> {
    #[cfg(unix)]
    std::fs::File::open(&paths.root)?.sync_all()?;
    #[cfg(windows)]
    let _ = paths;
    Ok(())
}

pub(super) fn ensure_database_id(paths: &PlatformPaths) -> io::Result<()> {
    if load::<uuid::Uuid>(&paths.root, DATABASE_ID)?.is_none() {
        save(&paths.root, DATABASE_ID, &uuid::Uuid::new_v4())?;
        sync_root(paths)?;
    }
    Ok(())
}

pub(in crate::worker) fn database_id(paths: &PlatformPaths) -> io::Result<uuid::Uuid> {
    load(&paths.root, DATABASE_ID)?.ok_or_else(super::invalid)
}

// Home-local state. Neither the bundle nor the Worker's database identity
// determines the incarnation of restored persona tickets.
pub(in crate::worker) const RESTORE_EPOCH: &str = "restore-epoch.v1.json";

#[cfg(test)]
pub(crate) fn advance_restore_epoch(paths: &PlatformPaths) -> io::Result<()> {
    save(&paths.root, RESTORE_EPOCH, &uuid::Uuid::new_v4())?;
    sync_root(paths)
}

pub(in crate::worker) fn restore_epoch(
    paths: &PlatformPaths,
) -> io::Result<crate::capture::persona_links::RestoreEpoch> {
    load(&paths.root, RESTORE_EPOCH).map(crate::capture::persona_links::RestoreEpoch)
}
