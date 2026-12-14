//! Resource policy for agent shell trees, not the desktop or the daemon.
use tokio::process::{Child, Command};

#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows::memory;

#[cfg(target_os = "linux")]
fn memory() -> Option<(u64, u64)> {
    let info = std::fs::read_to_string("/proc/meminfo").ok()?;
    let bytes = |key| {
        info.lines().find_map(|line| {
            line.strip_prefix(key)?.split_whitespace().next()?.parse::<u64>().ok()?.checked_mul(1024)
        })
    };
    Some((bytes("MemTotal:")?, bytes("MemAvailable:")?))
}

#[cfg(target_os = "macos")]
fn memory() -> Option<(u64, u64)> {
    fn value(key: &std::ffi::CStr) -> Option<u64> {
        let mut n = 0u64;
        let mut size = size_of::<u64>();
        // Darwin uses 32-bit page counts and a 64-bit physical memory size.
        let result = unsafe {
            libc::sysctlbyname(key.as_ptr(), (&raw mut n).cast(), &mut size, std::ptr::null_mut(), 0)
        };
        (result == 0).then_some(n)
    }
    let pages = value(c"vm.page_free_count")? + value(c"vm.page_inactive_count")?;
    Some((value(c"hw.memsize")?, pages * value(c"hw.pagesize")?))
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
fn memory() -> Option<(u64, u64)> { None }

fn budget(total: u64, available: u64) -> u64 {
    // Keep at least a fifth of current headroom, and a larger share on busy hosts.
    available.saturating_sub((total / 8).max(available / 5)).max(available / 2).max(1)
}

fn rust_defaults(command: &mut std::process::Command, bytes: u64, cpus: usize) {
    // Leave Cargo's own jobserver and libtest defaults alone on roomy machines.
    for (name, gib) in [("CARGO_BUILD_JOBS", 2), ("RUST_TEST_THREADS", 3)] {
        let jobs = (bytes / (gib << 30)).max(1);
        if jobs < cpus as u64 && std::env::var_os(name).is_none()
            && !command.get_envs().any(|(k, _)| k == name)
        {
            command.env(name, jobs.to_string());
        }
    }
}

#[cfg(target_os = "linux")]
fn scope(program: &str, bytes: u64) -> Command {
    let mut command = Command::new("/usr/bin/systemd-run");
    command.args(["--user", "--scope", "--quiet", "--collect", "--expand-environment=no", "--slice=neoismagents.slice"])
        .arg(format!("--property=MemoryHigh={}", bytes - bytes / 8))
        .arg(format!("--property=MemoryMax={bytes}"))
        .args(["--property=OOMPolicy=kill", "--", program]);
    command
}

pub(crate) struct Workload {
    pub command: Command,
    bytes: Option<u64>,
}

#[derive(Default)]
pub(crate) struct Guard {
    #[cfg(windows)]
    _job: Option<windows::Guard>,
}

#[cfg(target_os = "linux")]
fn scopes_available() -> bool {
    static SCOPES: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *SCOPES.get_or_init(|| {
        let run = |mut command: std::process::Command| {
            let Ok(mut child) = command.stderr(std::process::Stdio::null()).spawn() else { return false };
            let start = std::time::Instant::now();
            while start.elapsed() < std::time::Duration::from_secs(2) {
                if let Ok(Some(status)) = child.try_wait() { return status.success(); }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            let _ = child.kill();
            let _ = child.wait();
            false
        };
        // One aggregate budget across concurrent commands and language servers.
        let mut slice = std::process::Command::new("/usr/bin/systemctl");
        slice.args(["--user", "set-property", "--runtime", "neoismagents.slice",
            "CPUWeight=10", "IOWeight=10", "TasksMax=25%", "MemoryHigh=70%",
            "MemoryMax=85%", "MemorySwapMax=5%"]);
        run(scope("/bin/true", 32 << 20).into_std()) && run(slice)
    })
}

impl Workload {
    pub async fn new(program: &str, enabled: bool) -> Self {
        #[cfg(target_os = "linux")]
        if enabled {
            let program = program.to_owned();
            return tokio::task::spawn_blocking(move || Self::sync(&program, true)).await.expect("scope setup");
        }
        Self::sync(program, enabled)
    }

    pub fn sync(program: &str, enabled: bool) -> Self {
        let bytes = enabled.then(memory).flatten().map(|(t, a)| budget(t, a));
        #[cfg(target_os = "linux")]
        if let Some(limit) = bytes.filter(|_| scopes_available()) {
            return Self { command: scope(program, limit), bytes };
        }
        Self { command: Command::new(program), bytes }
    }

    pub fn spawn(mut self) -> std::io::Result<(Child, Guard)> {
        if let Some(bytes) = self.bytes {
            if let Ok(cpus) = std::thread::available_parallelism() {
                rust_defaults(self.command.as_std_mut(), bytes, cpus.get());
            }
            #[cfg(windows)]
            {
                let (child, job) = windows::spawn(&mut self.command, bytes)?;
                return Ok((child, Guard { _job: Some(job) }));
            }
        }
        Ok((self.command.spawn()?, Guard {
            #[cfg(windows)]
            _job: None,
        }))
    }
}

pub(crate) fn spawn_analyzer(command: &mut std::process::Command) -> std::io::Result<(std::process::Child, Guard)> {
    if let Some((total, available)) = memory() {
        let bytes = budget(total, available);
        if let Ok(cpus) = std::thread::available_parallelism() {
            rust_defaults(command, bytes, cpus.get());
        }
        #[cfg(windows)]
        {
            let (child, job) = windows::spawn_std(command, bytes)?;
            return Ok((child, Guard { _job: Some(job) }));
        }
    }
    Ok((command.spawn()?, Guard::default()))
}

impl Guard {
    pub async fn regulate(&self) -> std::convert::Infallible {
        #[cfg(windows)]
        if let Some(job) = &self._job {
            let mut throttled = false;
            loop {
                tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                let Some((total, available)) = memory() else { continue };
                let next = should_throttle(throttled, total, available);
                if next != throttled && job.throttle(next) {
                    throttled = next;
                }
            }
        }
        std::future::pending().await
    }
}

#[cfg(any(windows, test))]
fn should_throttle(throttled: bool, total: u64, available: u64) -> bool {
    available < if throttled { total / 5 } else { total / 8 }
}

pub(crate) fn failure(status: std::process::ExitStatus) -> Option<&'static str> {
    #[cfg(unix)]
    let killed = std::os::unix::process::ExitStatusExt::signal(&status) == Some(libc::SIGKILL)
        || status.code() == Some(137);
    #[cfg(windows)]
    let killed = matches!(status.code().map(|c| c as u32), Some(0xc0000017 | 0xc000012d));
    #[cfg(not(any(unix, windows)))]
    let killed = false;
    killed.then_some("Command killed, possibly due to memory pressure. Reduce parallelism or split the workload; for Rust try cargo test -j 1 -- --test-threads=1.")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn throttle_recovers_without_oscillating() {
        assert!(should_throttle(false, 100, 10));
        assert!(should_throttle(true, 100, 15));
        assert!(!should_throttle(true, 100, 22));
        assert!(!should_throttle(false, 100, 15));
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn isolated_shell_preserves_arguments_and_limits_descendants() {
        let mut workload = Workload::new("/bin/sh", true).await;
        if workload.command.as_std().get_program() != "/usr/bin/systemd-run" { return; }
        workload.command = scope("/bin/sh", 32 << 20);
        workload.command.args(["-c", "printf '%s' \"$1\"; /bin/sh -c 'exit 42'", "sh", "$HOME"])
            .stdout(std::process::Stdio::piped());
        let (child, _guard) = workload.spawn().unwrap();
        let out = child.wait_with_output().await.unwrap();
        assert_eq!(out.stdout, b"$HOME");
        assert_eq!(out.status.code(), Some(42));
    }

    #[test]
    fn parallelism_tracks_headroom_without_overriding_user_choices() {
        let mut cmd = Command::new("cargo");
        cmd.env("RUST_TEST_THREADS", "7");
        rust_defaults(cmd.as_std_mut(), budget(128 << 30, 112 << 30), 24);
        assert_eq!(cmd.as_std().get_envs().count(), 1);
        rust_defaults(cmd.as_std_mut(), budget(128 << 30, 8 << 30), 24);
        let env: std::collections::HashMap<_, _> = cmd.as_std().get_envs().collect();
        assert_eq!(env[std::ffi::OsStr::new("RUST_TEST_THREADS")], Some(std::ffi::OsStr::new("7")));
        if std::env::var_os("CARGO_BUILD_JOBS").is_none() {
            assert_eq!(env[std::ffi::OsStr::new("CARGO_BUILD_JOBS")], Some(std::ffi::OsStr::new("2")));
        }
    }
}