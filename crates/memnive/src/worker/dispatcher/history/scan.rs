use super::{CaptureAgent, CaptureSnapshot};
use crate::{directory_settings::EffectiveSettings, platform::directories::directory_key};
use memnive_core::{EnvironmentId, Scope, ScopeId};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    io,
    path::{Path, PathBuf},
    time::Duration,
};

pub(super) fn external_config_roots(
    home: &Path,
    environment: &BTreeMap<String, String>,
) -> Vec<PathBuf> {
    use crate::integration::variable;
    let mut roots = Vec::new();
    let profile = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    if let Some(path) = variable(environment, profile).map(Path::new)
        && path.is_absolute()
        && path != home
    {
        roots.push(path.to_owned());
    }
    if let Some(value) = variable(environment, "CODEX_HOME").filter(|s| !s.is_empty()) {
        let config = home.join(value);
        if let Some(name) = config.file_name()
            && (name == ".codex" || cfg!(windows) && name.eq_ignore_ascii_case(".codex"))
            && let Some(parent) = config.parent()
        {
            roots.push(parent.to_owned());
        }
    }
    roots
}

pub(super) struct ProjectBoundaries {
    home: PathBuf,
    skipped: Vec<PathBuf>,
}

impl ProjectBoundaries {
    pub(super) fn resolve(
        home: &Path,
        external: &[PathBuf],
        capture: &CaptureSnapshot,
    ) -> io::Result<Self> {
        let home = PathBuf::from(directory_key(home)?);
        // A user config counts as a project only when init or uninit recorded
        // its directory. Use the same inventory snapshot as capture filtering.
        let skipped = external
            .iter()
            .filter_map(|path| directory_key(path).ok().map(PathBuf::from))
            .chain(std::iter::once(home.clone()))
            .filter(|path| !capture.is_configured(CaptureAgent::Codex, path))
            .collect();
        Ok(Self { home, skipped })
    }
}

pub(super) fn settings(
    directory: &Path,
    boundaries: &ProjectBoundaries,
    capture: &CaptureSnapshot,
    read: impl FnOnce(&Path, Duration) -> io::Result<EffectiveSettings>,
) -> io::Result<EffectiveSettings> {
    let exists = match directory.metadata() {
        Ok(metadata) => metadata.is_dir(),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            false
        }
        Err(error) => return Err(error),
    };
    if exists {
        let mut above_home = directory != boundaries.home && boundaries.home.starts_with(directory);
        for ancestor in directory.ancestors() {
            let eligible = if above_home {
                capture.is_configured(CaptureAgent::Codex, ancestor)
            } else {
                !boundaries.skipped.iter().any(|root| root == ancestor)
            };
            if eligible && ancestor.join(".codex").join("config.toml").try_exists()? {
                return read(directory, Duration::from_millis(1800));
            }
            if ancestor == boundaries.home {
                above_home = true;
            }
        }
    }
    Ok(EffectiveSettings::Missing)
}

pub(super) fn project_paths(
    scopes: &[Scope],
    environment_id: EnvironmentId,
) -> BTreeMap<PathBuf, Option<ScopeId>> {
    let mut paths = BTreeMap::new();
    for scope in scopes {
        for item in scope
            .paths
            .iter()
            .filter(|item| item.environment_id == environment_id)
        {
            let path = Path::new(&item.path);
            if path.is_absolute()
                && let Ok(key) = directory_key(path)
            {
                let owner = paths.entry(PathBuf::from(key)).or_insert(Some(scope.id));
                if *owner != Some(scope.id) {
                    *owner = None;
                }
            }
        }
    }
    paths
}

pub(super) fn suggestion(
    directory: &Path,
    scopes: &[Scope],
    aliases: &BTreeMap<PathBuf, Option<ScopeId>>,
    settings: EffectiveSettings,
) -> Value {
    let (scope, reason) = match settings {
        EffectiveSettings::Disabled => (None, "disabled"),
        EffectiveSettings::Enabled(settings) => {
            let target = scopes
                .iter()
                .find(|scope| Some(&scope.name) == settings.access.capture_scope.as_ref());
            (
                target.map(|scope| scope.id),
                if target.is_some() { "init" } else { "none" },
            )
        }
        EffectiveSettings::Missing => {
            let mut matches = directory.ancestors().filter_map(|path| aliases.get(path));
            match matches.next().copied().flatten() {
                Some(id) if matches.all(|candidate| *candidate == Some(id)) => {
                    (Some(id), "projectPath")
                }
                _ => (None, "none"),
            }
        }
    };
    json!({"scopeId":scope.map(|id|id.to_string()),"reason":reason})
}

#[test]
fn external_user_config_does_not_hide_a_parent_project_or_require_other_roots() {
    let home = tempfile::tempdir().unwrap();
    let parent = home.path().join("repo");
    let child = parent.join("child");
    std::fs::create_dir_all(child.join(".codex")).unwrap();
    std::fs::write(child.join(".codex/config.toml"), "").unwrap();
    let environment = BTreeMap::from([("CODEX_HOME".into(), "repo/child/.codex".into())]);
    let mut external = external_config_roots(home.path(), &environment);
    let invalid = home.path().join("invalid\0root");
    assert!(directory_key(&invalid).is_err());
    external.push(invalid);
    let boundaries =
        ProjectBoundaries::resolve(home.path(), &external, &CaptureSnapshot::default()).unwrap();
    let directory = PathBuf::from(directory_key(&child).unwrap());
    let scan = || {
        settings(
            &directory,
            &boundaries,
            &CaptureSnapshot::default(),
            |_, _| Ok(EffectiveSettings::Disabled),
        )
        .unwrap()
    };
    assert!(matches!(scan(), EffectiveSettings::Missing));
    std::fs::create_dir(parent.join(".codex")).unwrap();
    std::fs::write(parent.join(".codex/config.toml"), "").unwrap();
    assert!(matches!(scan(), EffectiveSettings::Disabled));
}

#[test]
fn config_above_home_requires_a_recorded_codex_directory() {
    use crate::platform::directories::CodexDirectoryStore;

    let host = tempfile::tempdir().unwrap();
    let home = host.path().join("isolated");
    let project = home.join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::create_dir(host.path().join(".codex")).unwrap();
    std::fs::write(host.path().join(".codex/config.toml"), "").unwrap();

    let profile = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    let environment =
        BTreeMap::from([(profile.into(), host.path().to_string_lossy().into_owned())]);
    let external = external_config_roots(&home, &environment);
    let directory = PathBuf::from(directory_key(&project).unwrap());
    let mut reads = 0;
    let capture = CaptureSnapshot::read(&home, &[CaptureAgent::Codex]).unwrap();
    let boundaries = ProjectBoundaries::resolve(&home, &external, &capture).unwrap();
    assert!(matches!(
        settings(&directory, &boundaries, &capture, |_, _| {
            reads += 1;
            Ok(EffectiveSettings::Disabled)
        })
        .unwrap(),
        EffectiveSettings::Missing
    ));
    assert_eq!(reads, 0);

    CodexDirectoryStore::for_home(&home)
        .unwrap()
        .record(host.path())
        .unwrap();
    let capture = CaptureSnapshot::read(&home, &[CaptureAgent::Codex]).unwrap();
    let boundaries = ProjectBoundaries::resolve(&home, &external, &capture).unwrap();
    assert!(matches!(
        settings(&directory, &boundaries, &capture, |_, _| {
            reads += 1;
            Ok(EffectiveSettings::Disabled)
        })
        .unwrap(),
        EffectiveSettings::Disabled
    ));
    assert_eq!(reads, 1);
}
