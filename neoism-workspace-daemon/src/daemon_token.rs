//! Standalone-daemon token bootstrap (Wave 1B / Phase 0).
//!
//! The desktop's embedded daemon mints/loads `NEOISM_DAEMON_TOKEN` at
//! spawn time (see `neoism-frontend/desktop/src/embedded_daemon.rs`).
//! The **standalone** binary never did, so `auth::verify` had no token
//! to check: a non-loopback bind with `NEOISM_REQUIRE_AUTH=1` could not
//! be reached because the legacy `?token=` escape hatch had nothing to
//! compare against, and a release build with no token rejects every
//! upgrade outright (`auth::verify` → `AuthError::Missing`).
//!
//! This module mirrors the embedded logic so the two daemons share the
//! same on-disk token file:
//!
//!   * Path: Unix uses `$XDG_RUNTIME_DIR/neoism/daemon-token`
//!     (or `/tmp/neoism-$UID/daemon-token` when `XDG_RUNTIME_DIR` is
//!     unset). Windows uses `%TEMP%/neoism-<sanitized USERNAME>/daemon-token`,
//!     matching the desktop bootstrap and Agent credential verifier.
//!     Unix parent dirs/files are tightened to `0o700`/`0o600`.
//!   * Env var: `NEOISM_DAEMON_TOKEN` — set in-process if absent so the
//!     legacy `?token=` upgrade path (`auth::verify`) has something to
//!     compare against.
//!
//! We only ever log the **path**, never the token value, so the secret
//! never leaks into logs/journald. Operators read the token from the
//! `0o600` file themselves.
//!
//! Sharing the same file with the embedded daemon is intentional: a
//! desktop client on the same host that already minted a token can
//! reach a later-started standalone daemon with the value it already
//! has, and vice-versa.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

/// Environment variable the legacy `?token=` upgrade path verifies
/// against (see [`crate::auth::verify`]).
pub const DAEMON_TOKEN_ENV: &str = "NEOISM_DAEMON_TOKEN";

static MANAGED_PATH: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

fn provisioned() -> bool {
    std::env::var(DAEMON_TOKEN_ENV).is_ok_and(|s| !s.trim().is_empty())
}

pub(crate) fn ensure_managed_token(desktop: bool) -> PathBuf {
    let managed = !provisioned();
    let path = ensure_daemon_token();
    if managed || desktop {
        let _ = MANAGED_PATH.set(path.clone());
        // A relaunched GUI need not inherit the helper's environment. Mint a
        // separate local credential, never persist the inherited secret.
        if !managed {
            repair_managed_token();
        }
    }
    path
}

/// A new desktop can arrive after temp cleanup. Only the managed owner may
/// restore file provisioning. Never export an operator's environment secret.
pub(crate) fn repair_managed_token() {
    if let Some(path) = MANAGED_PATH.get() {
        if let Err(error) = load_or_create_daemon_token(path) {
            tracing::warn!(%error, "could not restore managed daemon credential");
        }
    }
}

/// Ensure `NEOISM_DAEMON_TOKEN` is set for the rest of the process.
///
/// If the env var is nonblank (operator-provisioned, or inherited
/// from a parent that ran the embedded daemon) we leave it untouched.
/// Otherwise we load the persisted token from
/// `$XDG_RUNTIME_DIR/neoism/daemon-token` or mint + persist a fresh one,
/// then export it in-process.
///
/// Returns the path the token lives at (for logging). On any disk
/// failure we still set a process-local token so the daemon comes up
/// reachable — we just can't persist it across restarts in that case.
pub fn ensure_daemon_token() -> PathBuf {
    let path = daemon_token_path();
    if provisioned() {
        // Already provisioned by the operator or a parent process; do
        // not clobber it. Still report the canonical path so the log
        // line is informative either way.
        return path;
    }

    let token = match load_or_create_daemon_token(&path) {
        Ok(token) => token,
        Err(error) => {
            tracing::warn!(
                error = %error,
                path = %path.display(),
                "could not load/persist daemon token file; using a process-local token (not persisted across restarts)",
            );
            generate_daemon_token()
        }
    };
    std::env::set_var(DAEMON_TOKEN_ENV, token);
    path
}

/// Load the token from `path` (trimming trailing newline) or mint a new
/// one and persist it `0o600`. Races (two daemons starting at once) are
/// resolved by re-reading the winner's file on `AlreadyExists`.
fn load_or_create_daemon_token(path: &PathBuf) -> io::Result<String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
        // Tighten the runtime sub-dir to 0o700 — best-effort; the file
        // itself is the real gate at 0o600.
        #[cfg(unix)]
        let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
        // Same tightening on Windows: owner+SYSTEM-only DACL. Warn-and-go on
        // failure — ACL-less filesystems must not block token bootstrap.
        #[cfg(windows)]
        if let Err(error) = crate::windows_acl::harden_owner_only(parent) {
            tracing::warn!(
                error = %error,
                path = %parent.display(),
                "could not tighten daemon token dir ACL; continuing",
            );
        }
    }

    // An existing valid credential should not need write access to the directory.
    if let Ok(existing) = fs::read_to_string(path) {
        if !existing.trim().is_empty() {
            return Ok(existing.trim().to_owned());
        }
    }
    // Serialize repair with first creation, including the interval before write_all.
    let guard = OpenOptions::new().create(true).truncate(false).write(true)
        .open(path.with_extension("lock"))?;
    guard.lock()?;
    match fs::read_to_string(path) {
        Ok(existing) => {
            let existing = existing.trim().to_string();
            if !existing.is_empty() {
                return Ok(existing);
            }
            // A crashed creator can leave a blank file. Never write through
            // an existing link or inherit an old file's permissions.
            if !fs::symlink_metadata(path)?.is_file() {
                return Err(io::ErrorKind::InvalidData.into());
            }
            fs::remove_file(path)?;
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }

    let token = generate_daemon_token();
    match OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(mut file) => {
            #[cfg(unix)]
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
            #[cfg(windows)]
            if let Err(error) = crate::windows_acl::harden_owner_only(path) {
                tracing::warn!(
                    error = %error,
                    path = %path.display(),
                    "could not tighten daemon token file ACL; continuing",
                );
            }
            file.write_all(token.as_bytes())?;
            file.write_all(b"\n")?;
            Ok(token)
        }
        // Lost a startup race: another daemon created the file between
        // our read and our create. Adopt whatever it wrote.
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            let existing = fs::read_to_string(path)?;
            let existing = existing.trim().to_string();
            if existing.is_empty() {
                Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("daemon token file is empty: {}", path.display()),
                ))
            } else {
                Ok(existing)
            }
        }
        Err(error) => Err(error),
    }
}

/// Two concatenated UUIDs → a 64-hex-char opaque secret. Matches the
/// embedded daemon's generator so a token minted by either side is
/// indistinguishable on the wire.
fn generate_daemon_token() -> String {
    format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}

/// Resolve the on-disk token path.
/// Every value the daemon currently trusts as ITS token: the canonical
/// on-disk token (the live trust root, shared with the desktop and the
/// agent-server) plus the env var captured at startup. Comparing against
/// both keeps long-lived processes working across a token-file rotation
/// (the runtime dir is a tmpfs recreated at login) in either direction —
/// stale env accepting the fresh file value and vice versa.
pub fn accepted_daemon_tokens() -> Vec<String> {
    let mut tokens = Vec::new();
    if let Ok(file) = fs::read_to_string(daemon_token_path()) {
        let file = file.trim().to_string();
        if !file.is_empty() {
            tokens.push(file);
        }
    }
    if let Ok(env) = std::env::var(DAEMON_TOKEN_ENV) {
        if !env.trim().is_empty() && !tokens.contains(&env) {
            tokens.push(env);
        }
    }
    tokens
}

pub fn daemon_token_path() -> PathBuf {
    neoism_agent_service_api::daemon_credential::canonical_daemon_token_path()
}

#[cfg(test)]
fn windows_daemon_token_path(username: Option<&str>) -> PathBuf {
    neoism_agent_service_api::daemon_credential::windows_daemon_token_path(&std::env::temp_dir(), username)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Mutex, OnceLock};

    #[test]
    fn managed_desktop_bootstrap_and_recovery() {
        const CHILD: &str = "NEOISM_TEST_MANAGED_RUNTIME";
        let Some(root) = std::env::var_os(CHILD) else {
            for case in ["fresh", "empty-file", "blank-env", "operator", "desktop-inherited"] {
                let dir = tempfile::tempdir().unwrap();
                let mut child = std::process::Command::new(std::env::current_exe().unwrap());
                child.args(["--exact", "daemon_token::tests::managed_desktop_bootstrap_and_recovery"])
                    .env_clear()
                    .env(CHILD, dir.path()).env("HOME", dir.path())
                    .env("XDG_RUNTIME_DIR", dir.path()).env("TMP", dir.path()).env("TEMP", dir.path())
                    .env("USERNAME", "Test User!").env("TEST_CASE", case);
                if matches!(case, "operator" | "desktop-inherited") { child.env(DAEMON_TOKEN_ENV, "operator-fixture"); }
                if case == "blank-env" { child.env(DAEMON_TOKEN_ENV, "  "); }
                assert!(child.status().unwrap().success());
            }
            return;
        };
        let path = daemon_token_path();
        assert_eq!(path, PathBuf::from(root).join(if cfg!(windows) {
            "neoism-Test-User-/daemon-token"
        } else { "neoism/daemon-token" }));
        let case = std::env::var("TEST_CASE").unwrap();
        if case == "empty-file" {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, "").unwrap();
        }
        ensure_managed_token(case == "desktop-inherited");
        if case == "operator" {
            repair_managed_token();
            assert!(!path.exists());
            assert!(crate::auth::verify(Some("operator-fixture")).is_ok());
            return;
        }
        let read = || fs::read_to_string(&path).unwrap().trim().to_owned();
        let initial = read();
        if case == "desktop-inherited" {
            assert!(initial != "operator-fixture");
            assert!(crate::auth::verify(Some("operator-fixture")).is_ok());
        }
        assert!(!initial.is_empty() && crate::auth::verify(Some(&initial)).is_ok());
        assert!(crate::cloud_auth::legacy_daemon_token_matches(&initial));
        repair_managed_token();
        assert!(read() == initial);
        fs::remove_file(&path).unwrap();
        repair_managed_token();
        assert!(!read().is_empty() && crate::auth::verify(Some(&read())).is_ok());
        assert!(crate::cloud_auth::legacy_daemon_token_matches(&read()));
        fs::write(&path, " \r\n").unwrap();
        repair_managed_token();
        assert!(!read().is_empty() && crate::auth::verify(Some(&read())).is_ok());
        assert!(crate::auth::verify(None).is_err());
        assert!(crate::auth::verify(Some("wrong")).is_err());
    }

    // `XDG_RUNTIME_DIR` + `NEOISM_DAEMON_TOKEN` are process-global; the
    // tests that mutate them must not race each other.
    static ENV_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

    fn env_lock() -> std::sync::MutexGuard<'static, ()> {
        ENV_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    struct EnvScope {
        prev_runtime: Option<std::ffi::OsString>,
        prev_token: Option<std::ffi::OsString>,
    }

    impl EnvScope {
        fn capture() -> Self {
            Self {
                prev_runtime: std::env::var_os("XDG_RUNTIME_DIR"),
                prev_token: std::env::var_os(DAEMON_TOKEN_ENV),
            }
        }
    }

    impl Drop for EnvScope {
        fn drop(&mut self) {
            match &self.prev_runtime {
                Some(v) => std::env::set_var("XDG_RUNTIME_DIR", v),
                None => std::env::remove_var("XDG_RUNTIME_DIR"),
            }
            match &self.prev_token {
                Some(v) => std::env::set_var(DAEMON_TOKEN_ENV, v),
                None => std::env::remove_var(DAEMON_TOKEN_ENV),
            }
        }
    }

    #[test]
    fn windows_token_path_matches_desktop_and_agent_convention() {
        for (username, suffix) in [
            (Some("Alice"), "Alice"),
            (Some("First Last_é"), "First-Last--"),
            (Some(""), "default"),
            (None, "default"),
        ] {
            assert_eq!(
                windows_daemon_token_path(username),
                std::env::temp_dir()
                    .join(format!("neoism-{suffix}"))
                    .join("daemon-token")
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_daemon_uses_shared_token_path() {
        assert_eq!(
            daemon_token_path(),
            windows_daemon_token_path(std::env::var("USERNAME").ok().as_deref())
        );
    }

    #[cfg(unix)]
    #[test]
    fn token_path_uses_xdg_runtime_dir_when_set() {
        let _guard = env_lock();
        let _scope = EnvScope::capture();
        std::env::set_var("XDG_RUNTIME_DIR", "/run/user/test");
        assert_eq!(
            daemon_token_path(),
            PathBuf::from("/run/user/test/neoism/daemon-token")
        );
    }

    #[test]
    fn token_path_falls_back_to_tmp_when_unset() {
        let _guard = env_lock();
        let _scope = EnvScope::capture();
        std::env::remove_var("XDG_RUNTIME_DIR");
        let path = daemon_token_path();
        let s = path.to_string_lossy();
        assert!(
            s.contains("neoism-") && s.ends_with("daemon-token"),
            "unexpected fallback token path: {s}"
        );
    }

    // This test redirects the runtime path with XDG_RUNTIME_DIR and checks
    // Unix mode bits; it must never bootstrap a user's real Windows token.
    #[cfg(unix)]
    #[test]
    fn ensure_mints_persists_and_reloads_same_token() {
        let _guard = env_lock();
        let _scope = EnvScope::capture();
        let dir = tempfile::tempdir().expect("tempdir");
        std::env::set_var("XDG_RUNTIME_DIR", dir.path());
        std::env::remove_var(DAEMON_TOKEN_ENV);

        // First call mints + persists + exports.
        let path = ensure_daemon_token();
        assert!(path.exists(), "token file should be written: {path:?}");
        let minted = std::env::var(DAEMON_TOKEN_ENV).expect("env exported");
        assert!(!minted.is_empty());

        // File is 0o600.
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "token file must be 0o600, got {mode:o}");

        // The on-disk value must match the exported env (trailing
        // newline trimmed).
        let on_disk = fs::read_to_string(&path).unwrap().trim().to_string();
        assert_eq!(on_disk, minted);

        // A fresh process (env cleared) loads the same persisted token.
        std::env::remove_var(DAEMON_TOKEN_ENV);
        let path2 = ensure_daemon_token();
        assert_eq!(path2, path);
        assert_eq!(std::env::var(DAEMON_TOKEN_ENV).unwrap(), minted);
    }

    #[test]
    fn ensure_does_not_clobber_preexisting_env_token() {
        let _guard = env_lock();
        let _scope = EnvScope::capture();
        let dir = tempfile::tempdir().expect("tempdir");
        std::env::set_var("XDG_RUNTIME_DIR", dir.path());
        std::env::set_var(DAEMON_TOKEN_ENV, "operator-provisioned");

        let _path = ensure_daemon_token();
        assert_eq!(
            std::env::var(DAEMON_TOKEN_ENV).unwrap(),
            "operator-provisioned",
            "pre-set token must not be overwritten",
        );
    }
}
