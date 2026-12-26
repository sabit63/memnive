//! Session identity uses Node's realpathSync spelling, not GetFinalPathNameByHandle.
//! Preserve the input case and 8.3 names of ordinary components; replace only
//! symlinks/junctions with their targets. This is not a filesystem access sandbox.
use std::{
    fs, io,
    path::{Component, Path, PathBuf},
};

pub(super) fn resolve(path: &Path) -> io::Result<PathBuf> {
    let mut path = normalize(path)?;
    'links: for _ in 0..256 {
        let mut walked = PathBuf::new();
        let mut parts = path.components();
        while let Some(part) = parts.next() {
            walked.push(part.as_os_str());
            if matches!(part, Component::Prefix(_) | Component::RootDir) {
                continue;
            }
            if fs::symlink_metadata(&walked)?.file_type().is_symlink() {
                // Match the reference's existence check before replacing a link.
                // The OS also rejects dangling links and cyclic target chains.
                fs::metadata(&walked)?;
                let target = fs::read_link(&walked)?;
                walked.pop();
                path = normalize(&walked.join(target).join(parts.as_path()))?;
                continue 'links;
            }
        }
        return Ok(path);
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidInput,
        "too many directory links",
    ))
}

fn normalize(path: &Path) -> io::Result<PathBuf> {
    // Resolve root-relative Windows paths on the current drive. Fully absolute
    // paths retain their spelling, including explicit extended-path prefixes.
    let absolute = if path.is_absolute() {
        path.to_owned()
    } else {
        std::path::absolute(path)?
    };
    let text = absolute
        .to_str()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "directory is not Unicode"))?;
    let separated = PathBuf::from(text.replace('/', "\\"));
    let mut result = PathBuf::new();
    for part in separated.components() {
        if part == Component::CurDir || part.as_os_str() == "." {
            continue;
        }
        if part == Component::ParentDir || part.as_os_str() == ".." {
            if result.file_name().is_some() {
                result.pop();
            }
        } else {
            result.push(part.as_os_str());
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preserves_input_case_in_existing_directories_and_rejects_missing_paths() {
        let root = tempfile::tempdir().unwrap();
        let mixed = root.path().join("MixedCase");
        fs::create_dir(&mixed).unwrap();
        let lower = PathBuf::from(mixed.to_str().unwrap().to_ascii_lowercase());
        assert_eq!(resolve(&lower).unwrap(), lower);
        assert_eq!(resolve(&mixed).unwrap(), mixed);
        assert!(resolve(&root.path().join("missing")).is_err());
        assert_eq!(
            normalize(Path::new(r"C:\One\Two\..\Three")).unwrap(),
            Path::new(r"C:\One\Three")
        );
        assert_eq!(
            normalize(Path::new(r"\\server\Share\One\..\Two")).unwrap(),
            Path::new(r"\\server\Share\Two")
        );
    }
}
