//! Shared host-only snapshot cache. One collector per root, at most two Git
//! collectors process-wide. Socket subscribers reuse the existing 2s status
//! budget; simultaneous panels/guests never spawn duplicate status processes.
use neoism_protocol::git::GitRepoStatus;
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};
use tokio::sync::{Mutex, Semaphore};

type Entry = Arc<Mutex<Option<(Instant, GitRepoStatus)>>>;
static CACHE: OnceLock<Mutex<HashMap<PathBuf, Entry>>> = OnceLock::new();
static BUDGET: Semaphore = Semaphore::const_new(2);

pub async fn snapshot(root: PathBuf) -> GitRepoStatus {
    let entry = {
        let mut cache = CACHE.get_or_init(Mutex::default).lock().await;
        if cache.len() >= 64 && !cache.contains_key(&root) {
            // Don't evict live collectors (which would defeat single-flight).
            cache.retain(|_, entry| Arc::strong_count(entry) > 1);
        }
        cache.entry(root.clone()).or_default().clone()
    };
    let mut cached = entry.lock().await;
    if let Some((at, value)) = cached.as_ref() {
        if at.elapsed() < Duration::from_secs(1) {
            return value.clone();
        }
    }
    let permit = BUDGET.acquire().await.expect("Git budget never closes");
    let workspace_root = root.to_string_lossy().into_owned();
    let value =
        tokio::task::spawn_blocking(move || super::git::collect_repo_snapshot(&root))
            .await
            .unwrap_or_else(|e| GitRepoStatus {
                workspace_root,
                repo_root: None,
                branch: None,
                upstream: None,
                files: vec![],
                error: Some(e.to_string()),
            });
    drop(permit);
    *cached = Some((Instant::now(), value.clone()));
    value
}

pub async fn invalidate(root: &std::path::Path) {
    let entry = CACHE
        .get_or_init(Mutex::default)
        .lock()
        .await
        .get(root)
        .cloned();
    if let Some(entry) = entry {
        *entry.lock().await = None;
    }
}

/// Avoid unbounded git processes/output on pathological repositories. Pipe
/// readers drain concurrently so the child cannot deadlock on a full pipe.
/// On timeout kill AND reap; reader memory is capped while excess is drained.
pub(super) fn output(
    command: &mut std::process::Command,
) -> std::io::Result<std::process::Output> {
    use std::{
        io::{Error, ErrorKind, Read},
        process::Stdio,
    };
    fn drain(mut input: impl Read) -> std::io::Result<Vec<u8>> {
        let mut kept = Vec::new();
        let mut overflow = false;
        let mut buf = [0u8; 8192];
        loop {
            let n = input.read(&mut buf)?;
            if n == 0 {
                return if overflow {
                    Err(Error::other("git snapshot exceeded 16 MiB output limit"))
                } else {
                    Ok(kept)
                };
            }
            let retain = n.min((16 * 1024 * 1024usize).saturating_sub(kept.len()));
            overflow |= retain < n;
            kept.extend_from_slice(&buf[..retain]);
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let out = std::thread::spawn(move || drain(stdout));
    let err = std::thread::spawn(move || drain(stderr));
    let deadline = Instant::now() + Duration::from_secs(5);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10))
            }
            result => {
                #[cfg(unix)]
                unsafe {
                    libc::kill(-(child.id() as i32), libc::SIGKILL);
                }
                #[cfg(windows)]
                {
                    // Embedded Windows hosts use a console-safe supervisor;
                    // killing only its PID leaves the actual git child alive.
                    let mut kill = std::process::Command::new("taskkill");
                    crate::windows_process::hide_std_command(&mut kill);
                    if let Ok(mut killer) = kill
                        .args(["/PID", &child.id().to_string(), "/T", "/F"])
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .spawn()
                    {
                        let until = Instant::now() + Duration::from_secs(2);
                        while matches!(killer.try_wait(), Ok(None))
                            && Instant::now() < until
                        {
                            std::thread::sleep(Duration::from_millis(10));
                        }
                        let _ = killer.kill();
                        let _ = killer.wait();
                    }
                }
                let _ = child.kill();
                let _ = child.wait();
                break Err(result.err().unwrap_or_else(|| {
                    Error::new(ErrorKind::TimedOut, "git snapshot timed out")
                }));
            }
        }
    };
    let stdout = out
        .join()
        .unwrap_or_else(|_| Err(Error::other("git stdout reader")))?;
    let stderr = err
        .join()
        .unwrap_or_else(|_| Err(Error::other("git stderr reader")))?;
    Ok(std::process::Output {
        status: status?,
        stdout,
        stderr,
    })
}
