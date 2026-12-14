//! Windows process-tree containment. Keep the returned guard until the command
//! finishes (including in the task which owns a background command).

use std::io;
use std::mem::{size_of, zeroed};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::null;

use tokio::process::{Child, Command};
use windows_sys::Win32::Foundation::{ERROR_NO_MORE_FILES, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First,
    Thread32Next,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_JOB_MEMORY,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectExtendedLimitInformation, SetInformationJobObject,
};
use windows_sys::Win32::System::SystemInformation::{
    GlobalMemoryStatusEx, MEMORYSTATUSEX,
};
use windows_sys::Win32::System::Threading::{
    CREATE_SUSPENDED, OpenThread, ResumeThread, THREAD_SUSPEND_RESUME,
};

/// Total and currently available physical memory, in bytes.
pub(super) fn memory() -> Option<(u64, u64)> {
    // SAFETY: MEMORYSTATUSEX is a plain C structure; dwLength identifies its size.
    let mut status: MEMORYSTATUSEX = unsafe { zeroed() };
    status.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: status is writable and initialized for this API.
    if unsafe { GlobalMemoryStatusEx(&mut status) } == 0 {
        None
    } else {
        Some((status.ullTotalPhys, status.ullAvailPhys))
    }
}

/// The sole, non-inheritable handle to the job. Closing it kills any remaining
/// members, including descendants that outlive the shell. OwnedHandle is Send,
/// so background tasks can retain this guard across awaits.
#[derive(Debug)]
#[must_use = "hold the job guard until the child completes"]
pub(super) struct Guard(OwnedHandle);

impl Guard {
    fn assign(&self, process: std::os::windows::io::RawHandle) -> io::Result<()> {
        // Windows 8+ nests a new empty job under the process's current job.
        // Share the parent across all native commands in this daemon, while
        // retaining independent lifetimes and cancellation for each child job.
        static PARENT: std::sync::OnceLock<Guard> = std::sync::OnceLock::new();
        if PARENT.get().is_none() {
            if let Some((total, _)) = memory() {
                let _ = PARENT.set(Self::new(total / 100 * 85)?);
            }
        }
        for job in PARENT.get().into_iter().chain(std::iter::once(self)) {
            // SAFETY: the caller owns the suspended process, and job is live.
            if unsafe { AssignProcessToJobObject(job.0.as_raw_handle(), process) } == 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(())
    }

    pub(super) fn throttle(&self, enabled: bool) -> bool {
        use windows_sys::Win32::System::JobObjects::{
            JOBOBJECT_CPU_RATE_CONTROL_INFORMATION, JobObjectCpuRateControlInformation,
            JOB_OBJECT_CPU_RATE_CONTROL_ENABLE, JOB_OBJECT_CPU_RATE_CONTROL_WEIGHT_BASED,
        };
        // Weight 1 yields to interactive processes but still uses idle cores.
        unsafe {
            let mut info: JOBOBJECT_CPU_RATE_CONTROL_INFORMATION = zeroed();
            if enabled {
                info.ControlFlags = JOB_OBJECT_CPU_RATE_CONTROL_ENABLE | JOB_OBJECT_CPU_RATE_CONTROL_WEIGHT_BASED;
                info.Anonymous.Weight = 1;
            }
            SetInformationJobObject(
                self.0.as_raw_handle(), JobObjectCpuRateControlInformation,
                (&raw const info).cast(), size_of::<JOBOBJECT_CPU_RATE_CONTROL_INFORMATION>() as u32,
            ) != 0
        }
    }
    fn new(budget: u64) -> io::Result<Self> {
        let budget = usize::try_from(budget)
            .ok()
            .filter(|bytes| *bytes != 0)
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "invalid Windows job memory budget",
                )
            })?;
        // SAFETY: null attributes make the handle non-inheritable; null name
        // creates a fresh private job rather than opening another process's job.
        let raw = unsafe { CreateJobObjectW(null(), null()) };
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: CreateJobObjectW returned a new, valid, owned handle.
        let guard = Self(unsafe { OwnedHandle::from_raw_handle(raw) });
        // SAFETY: this structure contains only C integer/pointer-sized fields.
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { zeroed() };
        limits.BasicLimitInformation.LimitFlags =
            JOB_OBJECT_LIMIT_JOB_MEMORY | JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        limits.JobMemoryLimit = budget;
        // No BREAKAWAY_OK/SILENT_BREAKAWAY_OK: descendants remain in the job.
        // SAFETY: the handle is live and limits has the required type and size.
        if unsafe {
            SetInformationJobObject(
                guard.0.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(guard)
    }
}

/// Spawn suspended, assign to the job, then resume; no child code can execute
/// (or spawn uncontained descendants) before job assignment. `budget` is a
/// nonzero byte limit on aggregate job committed memory, not resident memory.
/// Allocation above the limit fails; Windows does not necessarily kill the job.
///
/// This adds CREATE_SUSPENDED to Neoism's hidden-console flags, replacing any
/// caller-supplied flags (the Command API has no creation-flags getter). Do not
/// subsequently spawn this command directly: it retains CREATE_SUSPENDED.
/// Assignment failures, including incompatible enclosing jobs, fail closed.
pub(super) fn spawn(command: &mut Command, budget: u64) -> io::Result<(Child, Guard)> {
    let guard = Guard::new(budget)?;
    let mut child = command
        .creation_flags(CREATE_SUSPENDED | crate::windows_process::HIDDEN_CONSOLE)
        .spawn()?;
    let setup = (|| {
        let process = child
            .raw_handle()
            .ok_or_else(|| io::Error::other("spawned child has no process handle"))?;
        guard.assign(process)?;
        let pid = child
            .id()
            .ok_or_else(|| io::Error::other("spawned child has no process ID"))?;
        resume_initial_thread(pid)
    })();
    if let Err(error) = setup {
        // start_kill invokes TerminateProcess synchronously on Windows. This is
        // essential when assignment failed: dropping Child alone detaches it.
        // For an assigned child, dropping guard also kills the entire job.
        if let Err(kill_error) = child.start_kill() {
            return Err(io::Error::new(
                error.kind(),
                format!(
                    "job setup failed: {error}; child termination failed: {kill_error}"
                ),
            ));
        }
        return Err(error);
    }
    Ok((child, guard))
}

pub(super) fn spawn_std(command: &mut std::process::Command, budget: u64) -> io::Result<(std::process::Child, Guard)> {
    use std::os::windows::process::CommandExt;
    let guard = Guard::new(budget)?;
    let mut child = command.creation_flags(CREATE_SUSPENDED | crate::windows_process::HIDDEN_CONSOLE).spawn()?;
    let result = guard.assign(child.as_raw_handle()).and_then(|_| resume_initial_thread(child.id()));
    if let Err(err) = result {
        let _ = child.kill();
        return Err(err);
    }
    Ok((child, guard))
}

fn resume_initial_thread(pid: u32) -> io::Result<()> {
    // Tokio/std retain only the process handle, not CreateProcess's initial
    // thread handle. A newly created suspended process has its initial thread;
    // obtain that thread through the documented Toolhelp API.
    // SAFETY: TH32CS_SNAPTHREAD takes no pointers and ignores the PID argument.
    let raw = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
    if raw == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the successful snapshot call returned a new owned handle.
    let snapshot = unsafe { OwnedHandle::from_raw_handle(raw) };
    // SAFETY: THREADENTRY32 is a plain C structure initialized with its size.
    let mut entry: THREADENTRY32 = unsafe { zeroed() };
    entry.dwSize = size_of::<THREADENTRY32>() as u32;
    // SAFETY: the snapshot is live and entry is writable with the correct size.
    let mut found = unsafe { Thread32First(snapshot.as_raw_handle(), &mut entry) };
    while found != 0 {
        if entry.th32OwnerProcessID == pid {
            // SAFETY: request only resume rights, with handle inheritance off.
            let raw = unsafe { OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID) };
            if raw.is_null() {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: OpenThread returned a new owned handle.
            let thread = unsafe { OwnedHandle::from_raw_handle(raw) };
            // SAFETY: this is the thread of our already-contained child.
            return match unsafe { ResumeThread(thread.as_raw_handle()) } {
                u32::MAX => Err(io::Error::last_os_error()),
                1 => Ok(()),
                _ => Err(io::Error::other("unexpected initial thread suspend count")),
            };
        }
        entry.dwSize = size_of::<THREADENTRY32>() as u32;
        // SAFETY: the snapshot is live and entry remains a valid output buffer.
        found = unsafe { Thread32Next(snapshot.as_raw_handle(), &mut entry) };
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(ERROR_NO_MORE_FILES as i32) {
        Err(io::Error::other(
            "suspended child's initial thread not found",
        ))
    } else {
        Err(error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Stdio;
    use std::ptr::null_mut;
    use std::time::Duration;
    use tokio::time::timeout;
    use windows_sys::Win32::System::JobObjects::QueryInformationJobObject;

    const BUDGET: u64 = 256 * 1024 * 1024;

    #[test]
    fn reports_physical_memory() {
        let (total, available) = memory().expect("GlobalMemoryStatusEx");
        assert!(total > 0);
        assert!(available <= total);
    }

    #[test]
    fn job_has_exact_budget_and_tree_cleanup() {
        let guard = Guard::new(BUDGET).unwrap();
        // SAFETY: zero is valid for all fields of this output structure.
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { zeroed() };
        // SAFETY: the live job handle and writable output buffer match the API.
        assert_ne!(
            unsafe {
                QueryInformationJobObject(
                    guard.0.as_raw_handle(),
                    JobObjectExtendedLimitInformation,
                    (&mut limits as *mut JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                    size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                    null_mut(),
                )
            },
            0
        );
        assert_eq!(limits.JobMemoryLimit, BUDGET as usize);
        assert_eq!(
            limits.BasicLimitInformation.LimitFlags,
            JOB_OBJECT_LIMIT_JOB_MEMORY | JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
        );
        assert_eq!(
            Guard::new(0).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }

    #[tokio::test]
    async fn child_resumes_and_completes_with_guard_held() {
        let mut command = Command::new("cmd.exe");
        command
            .args(["/D", "/C", "echo contained"])
            .stdout(Stdio::piped());
        let (child, guard) = spawn(&mut command, BUDGET).unwrap();
        let output = timeout(Duration::from_secs(10), child.wait_with_output())
            .await
            .expect("child was resumed")
            .unwrap();
        assert!(output.status.success());
        assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "contained");
        drop(guard);
    }

    #[tokio::test]
    async fn dropping_guard_terminates_running_child() {
        let mut command = Command::new("cmd.exe");
        command.args(["/D", "/C", "for /L %i in (1,0,2) do @rem"]);
        let (mut child, guard) = spawn(&mut command, BUDGET).unwrap();
        drop(guard);
        let status = timeout(Duration::from_secs(10), child.wait())
            .await
            .expect("job close terminates the child")
            .unwrap();
        assert!(!status.success());
    }
}
