//! Windows: keep every process the Claude CLI starts inside one Job Object.
//!
//! npm's `claude.cmd` runs Claude Code as a child of cmd.exe, and Claude Code
//! may start processes of its own. Killing only the direct child leaves them
//! running, still able to write `.claude.json` after Memnive has decided the
//! outcome. A parent-PID walk such as `taskkill /T` misses descendants whose
//! parent has already exited, and can run before cmd.exe has created node.
//! Processes that a job member creates join the job, so closing the job ends
//! them all, whenever and wherever they were started. After the CLI exits and
//! its output closes, the job is released instead: what is left was started
//! on purpose and holds none of the CLI's output.
//! The child starts suspended and is resumed only after joining the job.
//! If creating or assigning the job fails, the operation fails and dropping
//! the kill-on-drop child ends it without running it.
use std::{
    io,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
};
use windows_sys::Win32::{
    Foundation::INVALID_HANDLE_VALUE,
    System::{
        Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
        },
        JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            SetInformationJobObject,
        },
        Threading::{OpenThread, ResumeThread, THREAD_SUSPEND_RESUME},
    },
};

/// Ends every process still in the job when dropped, unless released:
/// closing the only handle to a kill-on-close job terminates its processes.
pub(super) struct ProcessTree {
    job: OwnedHandle,
}

impl ProcessTree {
    /// Puts a child created with `CREATE_SUSPENDED` into a new job and then
    /// lets it run, so it cannot start a process outside the job. If creating
    /// or assigning the job fails, the child is never resumed; the caller
    /// must drop its kill-on-drop child to end it.
    pub(super) fn start(child: &tokio::process::Child) -> io::Result<Self> {
        let pid = child
            .id()
            .ok_or_else(|| io::Error::other("The Claude CLI exited before it started"))?;
        let job = Self::adopt(child)?;
        resume(pid)?;
        Ok(job)
    }

    /// Closes the job without ending what is still in it, after the CLI
    /// exited and its output closed. If the limit cannot be cleared, closing
    /// ends them.
    pub(super) fn release(self) {
        // SAFETY: an all-zero JOBOBJECT_EXTENDED_LIMIT_INFORMATION sets no
        // limit, which clears KILL_ON_JOB_CLOSE; it outlives the call.
        let limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: the job handle is owned by self.
        unsafe {
            SetInformationJobObject(
                self.job.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                std::mem::size_of_val(&limits) as u32,
            )
        };
    }

    fn adopt(child: &tokio::process::Child) -> io::Result<Self> {
        let process = child
            .raw_handle()
            .ok_or_else(|| io::Error::other("The Claude CLI exited before it started"))?;
        // SAFETY: a fresh, unnamed, non-inheritable job whose handle is owned
        // here. Children cannot hold it, so closing it ends the job.
        let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if job.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `job` is a valid handle that nothing else owns.
        let job = unsafe { OwnedHandle::from_raw_handle(job) };
        // SAFETY: an all-zero JOBOBJECT_EXTENDED_LIMIT_INFORMATION sets no limit.
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: the pointer and size describe `limits`, which outlives the call.
        if unsafe {
            SetInformationJobObject(
                job.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                std::mem::size_of_val(&limits) as u32,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `process` belongs to `child`, which outlives this call.
        if unsafe { AssignProcessToJobObject(job.as_raw_handle(), process) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { job })
    }
}

/// Resumes the threads of a process created suspended.
fn resume(pid: u32) -> io::Result<()> {
    // SAFETY: a snapshot of every thread in the system, owned below.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `snapshot` is a valid handle that nothing else owns.
    let snapshot = unsafe { OwnedHandle::from_raw_handle(snapshot) };
    // SAFETY: an all-zero THREADENTRY32 is valid once dwSize is set.
    let mut entry: THREADENTRY32 = unsafe { std::mem::zeroed() };
    entry.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
    let mut resumed = false;
    // SAFETY: `entry` is a writable THREADENTRY32 with its size set.
    let mut more = unsafe { Thread32First(snapshot.as_raw_handle(), &mut entry) } != 0;
    while more {
        if entry.th32OwnerProcessID == pid {
            // SAFETY: opens one thread of the child; the handle is owned below.
            let thread = unsafe { OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID) };
            if thread.is_null() {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: `thread` is a valid handle that nothing else owns.
            let thread = unsafe { OwnedHandle::from_raw_handle(thread) };
            // SAFETY: `thread` was opened with THREAD_SUSPEND_RESUME.
            if unsafe { ResumeThread(thread.as_raw_handle()) } == u32::MAX {
                return Err(io::Error::last_os_error());
            }
            resumed = true;
        }
        // SAFETY: as for Thread32First.
        more = unsafe { Thread32Next(snapshot.as_raw_handle(), &mut entry) } != 0;
    }
    if resumed {
        Ok(())
    } else {
        Err(io::Error::other("The Claude CLI has no thread to resume"))
    }
}
