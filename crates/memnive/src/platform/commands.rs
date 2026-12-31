use std::collections::BTreeMap;

/// Looks a variable up as the platform does. Windows names are
/// case-insensitive, and a shell started from Explorer passes PATH as `Path`.
pub(crate) fn variable<'a>(
    environment: &'a BTreeMap<String, String>,
    name: &str,
) -> Option<&'a str> {
    if !cfg!(windows) {
        return environment.get(name).map(String::as_str);
    }
    let values = environment
        .iter()
        .filter(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
        .collect::<Vec<_>>();
    if values.len() < 2 {
        return values.first().copied();
    }
    // Several spellings: Windows uses the first one in the environment block,
    // an order the map no longer has. The map holds this process's environment,
    // and this process's own lookup still follows that order.
    let current = std::env::var(name).ok();
    values
        .iter()
        .find(|value| current.as_deref() == Some(**value))
        .or(values.first())
        .copied()
}
/// Sets a variable so that `variable` reads this value back. On Windows the
/// other spellings of the name are removed first, which would otherwise be
/// chosen by this process's own lookup.
pub(crate) fn set_variable(environment: &mut BTreeMap<String, String>, name: &str, value: String) {
    if cfg!(windows) {
        environment.retain(|key, _| !key.eq_ignore_ascii_case(name));
    }
    environment.insert(name.to_owned(), value);
}

/// Resolve the executable and restrict the PATH seen by its child processes.
pub(crate) fn command_from_path(
    path: &str,
    candidates: &[&str],
) -> Option<tokio::process::Command> {
    let executable = super::find_program(path.as_ref(), candidates)?;
    let mut command = tokio::process::Command::new(executable);
    command
        .env_clear()
        .env("PATH", super::absolute_path_entries(path.as_ref()));
    Some(command)
}
