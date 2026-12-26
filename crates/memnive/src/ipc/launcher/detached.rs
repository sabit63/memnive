//! Windows: start the Worker with no handle of this process but NUL.
//!
//! Rust std always calls CreateProcessW with `bInheritHandles=TRUE`, so a
//! child gets every inheritable handle of its parent, not just its standard
//! handles. A hook or MCP server that starts the Worker would hand it pipes
//! that its own launcher passed down, and whoever reads them would wait for
//! the Worker to exit (sabit63/memnive#36). Clearing the inherit flag on known
//! handles cannot cover handles this process does not know about, so the
//! Worker is started with an explicit handle list instead.
use std::{
    ffi::OsString,
    io,
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::Path,
    ptr,
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, HANDLE_FLAG_INHERIT, SetHandleInformation},
    System::Threading::{
        CREATE_NEW_PROCESS_GROUP, CreateProcessW, DETACHED_PROCESS, DeleteProcThreadAttributeList,
        EXTENDED_STARTUPINFO_PRESENT, InitializeProcThreadAttributeList,
        LPPROC_THREAD_ATTRIBUTE_LIST, PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROCESS_INFORMATION,
        STARTF_USESTDHANDLES, STARTUPINFOEXW, STARTUPINFOW, UpdateProcThreadAttribute,
    },
};

/// Starts `program` detached, with NUL as its standard handles and no
/// other inherited handle, and returns its process handle.
pub(super) fn spawn(program: &Path, args: &[OsString]) -> io::Result<OwnedHandle> {
    let null = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("NUL")?;
    let handle = null.as_raw_handle();
    // SAFETY: `handle` belongs to `null`, which outlives the child's start.
    // Only a handle named in the list below reaches the child.
    if unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // Declared before the list: the value must stay alive until the list
    // is deleted, not only until CreateProcessW returns.
    let handles = [handle];
    let list = AttributeList::new()?;
    // SAFETY: `handles` outlives `list`, which is dropped first.
    if unsafe {
        UpdateProcThreadAttribute(
            list.list,
            0,
            PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
            handles.as_ptr().cast(),
            std::mem::size_of_val(&handles),
            ptr::null_mut(),
            ptr::null(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: an all-zero STARTUPINFOEXW is valid once its size is set.
    let mut startup: STARTUPINFOEXW = unsafe { std::mem::zeroed() };
    startup.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
    startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    startup.StartupInfo.hStdInput = handle;
    startup.StartupInfo.hStdOutput = handle;
    startup.StartupInfo.hStdError = handle;
    startup.lpAttributeList = list.list;
    let application = wide(program.as_os_str());
    let mut line = command_line(program.as_os_str(), args);
    // SAFETY: a zeroed PROCESS_INFORMATION is valid output space.
    let mut info: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: every pointer refers to a live, NUL-terminated buffer or
    // structure owned here. `bInheritHandles` is TRUE only so that the
    // handle list applies; the list names NUL alone.
    if unsafe {
        CreateProcessW(
            application.as_ptr(),
            line.as_mut_ptr(),
            ptr::null(),
            ptr::null(),
            1,
            EXTENDED_STARTUPINFO_PRESENT | CREATE_NEW_PROCESS_GROUP | DETACHED_PROCESS,
            ptr::null(),
            ptr::null(),
            // From the whole STARTUPINFOEXW: the callee reads past
            // StartupInfo into lpAttributeList.
            (&raw const startup).cast::<STARTUPINFOW>(),
            &mut info,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: CreateProcessW returned both handles, owned from here on.
    unsafe { CloseHandle(info.hThread) };
    // SAFETY: as above; nothing else owns the process handle.
    Ok(unsafe { OwnedHandle::from_raw_handle(info.hProcess) })
}

/// A one-entry PROC_THREAD_ATTRIBUTE_LIST, deleted on drop. The buffer
/// is held only to keep the list's memory alive.
struct AttributeList {
    list: LPPROC_THREAD_ATTRIBUTE_LIST,
    _buffer: Vec<usize>,
}
impl AttributeList {
    fn new() -> io::Result<Self> {
        let mut size = 0;
        // SAFETY: a null list asks only for the required size.
        unsafe { InitializeProcThreadAttributeList(ptr::null_mut(), 1, 0, &mut size) };
        let mut buffer = vec![0usize; size.div_ceil(std::mem::size_of::<usize>())];
        let list = buffer.as_mut_ptr().cast();
        // SAFETY: `buffer` is pointer-aligned, `size` bytes long, and kept
        // in the returned value for as long as the list is used.
        if unsafe { InitializeProcThreadAttributeList(list, 1, 0, &mut size) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            list,
            _buffer: buffer,
        })
    }
}
impl Drop for AttributeList {
    fn drop(&mut self) {
        // SAFETY: initialized in `new` and not used after this.
        unsafe { DeleteProcThreadAttributeList(self.list) };
    }
}

fn wide(value: &std::ffi::OsStr) -> Vec<u16> {
    value.encode_wide().chain([0]).collect()
}

/// A command line that the C runtime splits back into `program` and
/// `args`: each argument is quoted when needed, and backslashes before a
/// quote are doubled.
pub(super) fn command_line(program: &std::ffi::OsStr, args: &[OsString]) -> Vec<u16> {
    let mut line = Vec::new();
    for (index, arg) in std::iter::once(program)
        .chain(args.iter().map(OsString::as_os_str))
        .enumerate()
    {
        if index > 0 {
            line.push(u16::from(b' '));
        }
        let arg = arg.encode_wide().collect::<Vec<_>>();
        let quote = arg.is_empty()
            || arg
                .iter()
                .any(|&c| c == u16::from(b' ') || c == u16::from(b'\t') || c == u16::from(b'"'));
        if !quote {
            line.extend(arg);
            continue;
        }
        line.push(u16::from(b'"'));
        let mut backslashes = 0;
        for c in arg {
            if c == u16::from(b'\\') {
                backslashes += 1;
                continue;
            }
            let repeat = if c == u16::from(b'"') {
                backslashes * 2 + 1
            } else {
                backslashes
            };
            line.extend(std::iter::repeat_n(u16::from(b'\\'), repeat));
            backslashes = 0;
            line.push(c);
        }
        // Backslashes before the closing quote would escape it.
        line.extend(std::iter::repeat_n(u16::from(b'\\'), backslashes * 2));
        line.push(u16::from(b'"'));
    }
    line.push(0);
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_command_line_round_trips_through_the_c_runtime_rules() {
        let line = |args: &[&str]| {
            let args = args.iter().map(OsString::from).collect::<Vec<_>>();
            let line = command_line("memnive.exe".as_ref(), &args);
            String::from_utf16(&line[..line.len() - 1]).unwrap()
        };
        assert_eq!(line(&["__worker", "--home"]), "memnive.exe __worker --home");
        assert_eq!(
            line(&[r"C:\Users\A B\home"]),
            r#"memnive.exe "C:\Users\A B\home""#
        );
        // A trailing backslash inside quotes is doubled, so it stays one.
        assert_eq!(line(&[r"C:\A B\"]), r#"memnive.exe "C:\A B\\""#);
        assert_eq!(line(&[r#"a\"b"#]), r#"memnive.exe "a\\\"b""#);
        assert_eq!(line(&[""]), r#"memnive.exe """#);
        // Parsed back as the Worker's std::env::args_os does, each argument
        // comes out unchanged.
        for args in [
            &["__worker", "--home", r"C:\Users\A B\home"][..],
            &[r"C:\A B\", r"C:\plain\", r"\\?\C:\A B\"],
            &[r#"a\"b"#, r#"say "hi""#, "", r"\\server\share\x y"],
            &["C:\\ユーザー\\ホーム ディレクトリ"],
        ] {
            assert_eq!(split(&line(args)), args, "{}", line(args));
        }
    }
    /// The C runtime's splitting of the arguments after argv[0], which Rust
    /// std uses for `args_os` on Windows.
    fn split(line: &str) -> Vec<String> {
        let mut chars = line.chars().peekable();
        // argv[0] ends at the first space; it is never quoted here.
        while chars.next_if(|c| *c != ' ').is_some() {}
        let mut args = Vec::new();
        loop {
            while chars.next_if(|c| *c == ' ' || *c == '\t').is_some() {}
            if chars.peek().is_none() {
                return args;
            }
            let (mut arg, mut quoted) = (String::new(), false);
            while let Some(&c) = chars.peek() {
                match c {
                    ' ' | '\t' if !quoted => break,
                    '\\' => {
                        let mut backslashes = 0;
                        while chars.next_if_eq(&'\\').is_some() {
                            backslashes += 1;
                        }
                        if chars.peek() == Some(&'"') {
                            arg.extend(std::iter::repeat_n('\\', backslashes / 2));
                            if backslashes % 2 == 1 {
                                arg.push('"');
                                chars.next();
                            }
                        } else {
                            arg.extend(std::iter::repeat_n('\\', backslashes));
                        }
                    }
                    '"' => {
                        chars.next();
                        if quoted && chars.next_if_eq(&'"').is_some() {
                            arg.push('"');
                        } else {
                            quoted = !quoted;
                        }
                    }
                    _ => {
                        arg.push(c);
                        chars.next();
                    }
                }
            }
            args.push(arg);
        }
    }
}
