//! Windows launches an OS script outside the runtime so its temporary EXE can
//! also be removed after it exits. The original CLI reports handoff, not removal.
use crate::platform;
use serde_json::json;
use sha2::{Digest, Sha256};
#[cfg(windows)]
use std::path::PathBuf;
use std::{
    fs,
    io::{self, Read, Write},
    path::Path,
};

const SCRIPT: &str = r#"param([string]$Work, [int]$ParentId, [string]$ParentStarted)
$ErrorActionPreference = 'Stop'
$result = Join-Path $Work 'result.json'
$utf8 = New-Object System.Text.UTF8Encoding($false)
$OutputEncoding = $utf8
[Console]::OutputEncoding = $utf8
try {
  $parent = [System.Diagnostics.Process]::GetProcessById($ParentId)
  # Force a lifetime handle open before acknowledging the handoff.
  $null = $parent.Handle
  if ($parent.StartTime.ToUniversalTime().ToFileTimeUtc().ToString() -ne $ParentStarted) {
    throw 'The uninstall parent process identity changed.'
  }
  [System.IO.File]::WriteAllText((Join-Path $Work 'ready'), 'ready', $utf8)
  $parent.WaitForExit()
  $parent.Dispose()
  $options = Get-Content -LiteralPath (Join-Path $Work 'arguments.json') -Raw -Encoding UTF8 | ConvertFrom-Json
  $arguments = @($options.arguments | ForEach-Object { [string]$_ })
  $ErrorActionPreference = 'Continue'
  try {
    $output = & (Join-Path $Work 'memnive.exe') @arguments 2> (Join-Path $Work 'stderr.log')
  } finally {
    $ErrorActionPreference = 'Stop'
  }
  $code = $LASTEXITCODE
  $text = [string]::Join([Environment]::NewLine, [string[]]$output)
  $reply = ConvertFrom-Json -InputObject $text
  if ($code -eq 0 -and $reply.outcome -ne 'ok') { $code = 1 }
  [System.IO.File]::WriteAllText($result, $text, $utf8)
} catch {
  $code = 1
  $failure = @{schemaVersion=1;command='uninstall';outcome='error';data=@{};issues=@(@{severity='error';code='INTERNAL';message=$_.Exception.Message})} | ConvertTo-Json -Depth 8 -Compress
  [System.IO.File]::WriteAllText($result, $failure, $utf8)
} finally {
  foreach ($name in @('memnive.exe', 'arguments.json', 'ready', 'handoff.ps1')) {
    Remove-Item -LiteralPath (Join-Path $Work $name) -Force -ErrorAction SilentlyContinue
  }
}
exit $code
"#;

fn write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = platform::open_private_file(path, true)?;
    file.write_all(bytes)?;
    file.sync_all()
}

fn prepare(
    executable: &Path,
    home: Option<&Path>,
    purge: bool,
    review: &str,
) -> io::Result<tempfile::TempDir> {
    let mut builder = tempfile::Builder::new();
    builder.prefix("memnive-uninstall-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    let work = builder.tempdir()?;
    platform::ensure_private_directory(work.path())?;
    // Copy into an already-private file; never publish an executable with
    // inherited shared permissions while preparing the handoff.
    let mut source = fs::File::open(executable)?;
    if !source.metadata()?.is_file() || source.metadata()?.len() > 512 * 1024 * 1024 {
        return Err(io::Error::other("Uninstall executable failed validation."));
    }
    let path = work.path().join("memnive.exe");
    let mut copy = platform::open_private_file(&path, true)?;
    io::copy(&mut source, &mut copy)?;
    copy.sync_all()?;
    drop(copy);
    let hash = |mut file: fs::File| -> io::Result<Vec<u8>> {
        let mut hasher = Sha256::new();
        let mut bytes = [0; 64 * 1024];
        loop {
            let count = file.read(&mut bytes)?;
            if count == 0 {
                return Ok(hasher.finalize().to_vec());
            }
            hasher.update(&bytes[..count]);
        }
    };
    if hash(fs::File::open(executable)?)? != hash(platform::read_private_file(&path)?)? {
        return Err(io::Error::other(
            "Uninstall executable changed during copy.",
        ));
    }
    let mut arguments = vec!["__uninstall".to_owned()];
    if let Some(home) = home {
        let path = home
            .to_str()
            .ok_or_else(|| io::Error::other("Home is not Unicode."))?;
        // PowerShell 5.1 leaves a trailing backslash against the closing quote.
        let path = if home.parent().is_some() {
            path.trim_end_matches(std::path::is_separator)
        } else {
            path
        };
        arguments.push("--home".into());
        arguments.push(path.into());
    }
    arguments.extend([
        "--yes".into(),
        "--json".into(),
        "--review".into(),
        review.into(),
    ]);
    if purge {
        arguments.push("--purge".into());
    }
    write(
        &work.path().join("arguments.json"),
        serde_json::to_string(&json!({"arguments":arguments}))?.as_bytes(),
    )?;
    write(&work.path().join("handoff.ps1"), SCRIPT.as_bytes())?;
    Ok(work)
}

#[cfg(windows)]
pub async fn start(
    executable: &Path,
    home: Option<&Path>,
    purge: bool,
    plan: &super::UninstallFiles,
) -> io::Result<PathBuf> {
    use std::{process::Stdio, time::Duration};
    use windows_sys::Win32::{
        Foundation::FILETIME,
        System::Threading::{CREATE_NO_WINDOW, GetCurrentProcess, GetProcessTimes},
    };
    let mut started = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let mut exited = started;
    let mut kernel = started;
    let mut user = started;
    // SAFETY: valid writable FILETIME outputs and the current process pseudo handle.
    if unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut started,
            &mut exited,
            &mut kernel,
            &mut user,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let started = (u64::from(started.dwHighDateTime) << 32) | u64::from(started.dwLowDateTime);
    let work = prepare(executable, home, purge, &plan.review_sha256())?;
    // PowerShell must update an already-private file so the readiness check can
    // retain its protected-ACL validation.
    write(&work.path().join("ready"), b"")?;
    if plan.contains_executable(&work.path().join("memnive.exe")) {
        return Err(io::Error::other(
            "Uninstall temporary directory is inside a removal target; nothing was removed.",
        ));
    }
    let stdout = platform::open_private_file(&work.path().join("launcher.log"), true)?;
    let stderr = platform::open_private_file(&work.path().join("launcher-error.log"), true)?;
    let mut child = crate::release::spawn_powershell_file(|command| {
        command
            .arg(work.path().join("handoff.ps1"))
            .arg(work.path())
            .arg(std::process::id().to_string())
            .arg(started.to_string())
            .current_dir(work.path())
            .stdin(Stdio::null())
            .stdout(Stdio::from(stdout.try_clone()?))
            .stderr(Stdio::from(stderr.try_clone()?))
            .creation_flags(CREATE_NO_WINDOW);
        Ok(())
    })?;
    let ready = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Ok(file) = platform::read_private_file(&work.path().join("ready")) {
                let mut text = String::new();
                file.take(6).read_to_string(&mut text)?;
                if text == "ready" {
                    return Ok(());
                }
            }
            if child.try_wait()?.is_some() {
                return Err(io::Error::other(
                    "Uninstall handoff launcher failed; nothing was removed.",
                ));
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await;
    match ready {
        Ok(Ok(())) => {
            let path = work.keep();
            Ok(path.join("result.json"))
        }
        error => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            Err(match error {
                Ok(Err(error)) => error,
                _ => io::Error::new(
                    io::ErrorKind::TimedOut,
                    "Uninstall handoff timed out; nothing was removed.",
                ),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn private_copy_and_argument_file_preserve_spaces_quotes_and_review() {
        let source = tempfile::tempdir().unwrap();
        let executable = source.path().join("source.exe");
        fs::write(&executable, b"synthetic executable").unwrap();
        let home = source.path().join("home ' with spaces & dollars$");
        for purge in [false, true] {
            let work = prepare(&executable, Some(&home.join("")), purge, "review-hash").unwrap();
            assert_eq!(
                fs::read(work.path().join("memnive.exe")).unwrap(),
                b"synthetic executable"
            );
            platform::validate_private_directory(work.path()).unwrap();
            for name in ["memnive.exe", "arguments.json", "handoff.ps1"] {
                platform::read_private_file(&work.path().join(name)).unwrap();
            }
            let value: serde_json::Value =
                serde_json::from_slice(&fs::read(work.path().join("arguments.json")).unwrap())
                    .unwrap();
            assert_eq!(value["arguments"][2], home.to_str().unwrap());
            assert_eq!(value["arguments"][6], "review-hash");
            assert_eq!(
                value["arguments"].as_array().unwrap().len(),
                if purge { 8 } else { 7 }
            );
        }
    }
}
