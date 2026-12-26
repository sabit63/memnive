use super::{ancestors, open_regular};
use std::{io, path::Path};
use tokio::process::{Child, Command};

/// Start a script without searching PATH. Configuration is repeated only if
/// the preferred shell fails to spawn, before a child exists.
#[cfg(windows)]
pub fn spawn_powershell_file(
    configure: impl Fn(&mut Command) -> io::Result<()>,
) -> io::Result<Child> {
    let program_files = std::env::var_os("ProgramFiles");
    let system_root = std::env::var_os("SystemRoot");
    spawn(
        program_files.as_deref().map(Path::new),
        system_root.as_deref().map(Path::new),
        configure,
    )
}

fn spawn(
    program_files: Option<&Path>,
    system_root: Option<&Path>,
    configure: impl Fn(&mut Command) -> io::Result<()>,
) -> io::Result<Child> {
    if let Some(mut command) = preferred(program_files) {
        configure(&mut command)?;
        match command.spawn() {
            Ok(child) => return Ok(child),
            Err(error) if system_root.is_none_or(|root| !root.is_absolute()) => return Err(error),
            Err(_) => {}
        }
    }
    let mut command = fallback(system_root)?;
    configure(&mut command)?;
    command.spawn()
}

fn preferred(program_files: Option<&Path>) -> Option<Command> {
    let root = program_files.filter(|p| p.is_absolute())?;
    let directory = root.join("PowerShell").join("7");
    ancestors(root, &directory).ok()?;
    let executable = directory.join("pwsh.exe");
    open_regular(&executable, u64::MAX).ok()?;
    Some(script(&executable))
}

fn fallback(system_root: Option<&Path>) -> io::Result<Command> {
    let root = system_root
        .filter(|p| p.is_absolute())
        .ok_or_else(|| io::Error::other("Windows system directory is unavailable."))?;
    let v1 = root.join("System32").join("WindowsPowerShell").join("v1.0");
    let mut command = script(&v1.join("powershell.exe"));
    // Point 5.1 at its own built-in modules so pwsh's PSModulePath cannot break
    // module autoloading and empty USERPROFILE cannot crash 5.1 startup.
    command.env("PSModulePath", v1.join("Modules"));
    Ok(command)
}

fn script(executable: &Path) -> Command {
    let mut command = Command::new(executable);
    command.args([
        "-NoLogo",
        "-NoProfile",
        "-NonInteractive",
        "-ExecutionPolicy",
        "Bypass",
        "-File",
    ]);
    command
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn prefers_a_regular_pwsh_and_isolates_the_system_fallback() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        let pwsh = root.join("PowerShell").join("7").join("pwsh.exe");
        let v1 = root.join("System32").join("WindowsPowerShell").join("v1.0");
        let system = v1.join("powershell.exe");
        let modules = v1.join("Modules");
        let check_fallback = |program_files| {
            assert!(preferred(program_files).is_none());
            let command = fallback(Some(root)).unwrap();
            assert_eq!(command.as_std().get_program(), system);
            assert!(command.as_std().get_envs().any(|(k, v)| {
                k.eq_ignore_ascii_case("PSModulePath") && v == Some(modules.as_os_str())
            }));
        };
        check_fallback(None);
        check_fallback(Some(Path::new("relative")));
        check_fallback(Some(root));
        assert!(fallback(Some(Path::new("relative"))).is_err());
        assert!(fallback(None).is_err());
        fs::create_dir_all(&pwsh).unwrap();
        check_fallback(Some(root));
        fs::remove_dir(&pwsh).unwrap();
        #[cfg(unix)]
        {
            fs::write(root.join("other"), []).unwrap();
            std::os::unix::fs::symlink(root.join("other"), &pwsh).unwrap();
            check_fallback(Some(root));
            fs::remove_file(&pwsh).unwrap();
        }
        fs::write(&pwsh, []).unwrap();
        let command = preferred(Some(root)).unwrap();
        assert_eq!(command.as_std().get_program(), pwsh);
        assert_eq!(command.as_std().get_envs().count(), 0);
    }

    #[tokio::test]
    async fn retries_only_when_pwsh_fails_to_spawn() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        let pwsh = root.join("PowerShell").join("7").join("pwsh.exe");
        let system = root
            .join("System32")
            .join("WindowsPowerShell")
            .join("v1.0")
            .join("powershell.exe");
        fs::create_dir_all(pwsh.parent().unwrap()).unwrap();
        fs::create_dir_all(system.parent().unwrap()).unwrap();
        fs::write(&pwsh, []).unwrap();
        // An invalid executable cannot start. The fallback should receive the same script.
        let attempts = std::cell::RefCell::new(Vec::new());
        let configure = |command: &mut Command| {
            attempts
                .borrow_mut()
                .push(command.as_std().get_program().to_owned());
            command.arg("installer.ps1");
            Ok(())
        };
        assert!(spawn(Some(root), Some(root), configure).is_err());
        assert_eq!(*attempts.borrow(), [pwsh.as_os_str(), system.as_os_str()]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::write(&system, "#!/bin/sh\nexit 0\n").unwrap();
            fs::set_permissions(&system, fs::Permissions::from_mode(0o700)).unwrap();
            let mut child = spawn(Some(root), Some(root), configure).unwrap();
            assert!(child.wait().await.unwrap().success());
            fs::write(&pwsh, "#!/bin/sh\nexit 23\n").unwrap();
            fs::set_permissions(&pwsh, fs::Permissions::from_mode(0o700)).unwrap();
            attempts.borrow_mut().clear();
            let mut child = spawn(Some(root), Some(root), configure).unwrap();
            assert_eq!(child.wait().await.unwrap().code(), Some(23));
            assert_eq!(*attempts.borrow(), [pwsh.as_os_str()]);
        }
    }
}
