fn marked(entry: &[u8]) -> bool {
    let Ok(entry) = std::str::from_utf8(entry) else {
        return false;
    };
    let mut desktop_entry = false;
    for line in entry.lines() {
        if line.starts_with('[') {
            desktop_entry = line == "[Desktop Entry]";
        } else if desktop_entry && line == "X-Memnive-Shortcut=1" {
            return true;
        }
    }
    false
}

fn value(raw: &str) -> String {
    raw.replace('\\', "\\\\")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
        .replace('\t', "\\t")
}

fn argument(raw: &str) -> String {
    let mut quoted = String::from("\"");
    for ch in raw.chars() {
        match ch {
            '"' | '`' | '$' | '\\' => quoted.push('\\'),
            '%' => quoted.push('%'),
            _ => {}
        }
        quoted.push(ch);
    }
    quoted.push('"');
    // Desktop Entry strings are unescaped once before Exec argument quoting is interpreted.
    value(&quoted)
}

fn entry(desktop: &str, home: &str, icon: &str) -> String {
    format!(
        "[Desktop Entry]\nType=Application\nName=Memnive\nExec={} --home {}\nIcon={}\nTerminal=false\nCategories=Utility;\nX-Memnive-Shortcut=1\n",
        argument(desktop),
        argument(home),
        value(icon)
    )
}

#[cfg(all(unix, not(target_os = "macos")))]
pub(super) mod native {
    use crate::shortcut::{Action, Shortcut, metadata, path_text, read_file};
    use std::{
        fs,
        io::{self, Write},
        path::Path,
    };

    const ICON: &[u8] = include_bytes!("../../../memnive-desktop/icons/icon.png");

    fn content(link: &Shortcut, desktop: &Path) -> io::Result<String> {
        Ok(super::entry(
            path_text(desktop)?,
            path_text(&link.home)?,
            path_text(&link.icon)?,
        ))
    }
    pub(in crate::shortcut) fn matching_icon(link: &Shortcut) -> io::Result<bool> {
        link.check_parent(&link.icon)?;
        Ok(read_file(&link.icon)?.as_deref() == Some(ICON))
    }
    pub(in crate::shortcut) fn can_write_icon(link: &Shortcut, owned: bool) -> io::Result<bool> {
        link.check_parent(&link.icon)?;
        let Some(meta) = metadata(&link.icon)? else {
            return Ok(true);
        };
        Ok(meta.is_file() && (owned || matching_icon(link)?))
    }
    pub(in crate::shortcut) fn owned(link: &Shortcut) -> io::Result<bool> {
        Ok(read_file(&link.path)?.is_some_and(|bytes| super::marked(&bytes)))
    }
    pub(in crate::shortcut) fn matches(link: &Shortcut, desktop: &Path) -> io::Result<bool> {
        Ok(
            read_file(&link.path)?.as_deref() == Some(content(link, desktop)?.as_bytes())
                && matching_icon(link)?,
        )
    }
    fn publish(path: &Path, bytes: &[u8], replace: bool) -> io::Result<()> {
        let parent = path.parent().expect("launcher file has a parent");
        fs::create_dir_all(parent)?;
        let mut stage = tempfile::NamedTempFile::new_in(parent)?;
        stage.write_all(bytes)?;
        if replace {
            stage.persist(path)
        } else {
            stage.persist_noclobber(path)
        }
        .map_err(|e| e.error)?;
        Ok(())
    }
    pub(in crate::shortcut) fn write(
        link: &Shortcut,
        desktop: &Path,
        action: Action,
    ) -> io::Result<()> {
        let content = content(link, desktop)?;
        let replace = action == Action::Update;
        if replace && !owned(link)? {
            return Err(io::Error::other("Dashboard shortcut ownership changed."));
        }
        if !matching_icon(link)? {
            publish(&link.icon, ICON, replace)?;
        }
        publish(&link.path, content.as_bytes(), replace)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_entry_quotes_arguments_and_recognizes_its_own_group() {
        let contents = entry("/d e/%f", "/h\"$`\\", "/a\\b/m.png");
        assert!(contents.contains(r#"Exec="/d e/%%f" --home "/h\\"\\$\\`\\\\""#));
        assert!(contents.contains("Icon=/a\\\\b/m.png\n"));
        assert!(marked(contents.as_bytes()));
        assert!(!marked(b"[Desktop Action Other]\nX-Memnive-Shortcut=1\n"));
    }
}
