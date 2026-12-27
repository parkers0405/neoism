//! Standalone Unix test. Pass `-- /absolute/path/to/libghostty-vt.dylib`
//! (or .so) to additionally exercise Rune's real headless VT and reply path.
use neoism_terminal_pty::{PtySession, PtySessionConfig};
use std::io::ErrorKind;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[allow(dead_code, unused_imports)]
#[path = "../../../rune/app/src/ghostty/mod.rs"]
mod ghostty;

fn main() {
    let mut args = std::env::args_os().skip(1);
    let arg = args.next();
    assert!(args.next().is_none());
    if arg.as_deref() == Some(std::ffi::OsStr::new("--worker")) {
        exercise();
        return;
    }

    // PtySession inherits its caller's environment. Re-exec rather than mutating
    // process globals, and keep cleanup in the parent even on worker panic.
    let sandbox = tempfile::Builder::new()
        .prefix("pty-test-")
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in("/tmp")
        .unwrap();
    let root = sandbox.path().canonicalize().unwrap();
    for dir in ["home", "project", "tmp"] {
        std::fs::create_dir(root.join(dir)).unwrap();
    }
    let mut worker = Command::new(std::env::current_exe().unwrap());
    worker.arg("--worker").stdin(Stdio::null()).current_dir(&root).env_clear()
        .env("HOME", root.join("home"))
        .env("TMPDIR", root.join("tmp"))
        .env("PATH", "/usr/bin:/bin")
        .env("USER", "fixture")
        .env("SHELL", "/bin/sh");
    if let Some(path) = arg {
        let path = Path::new(&path);
        assert!(path.is_absolute() && path.is_file(), "expected trusted local VT library");
        worker.env("NEOISM_GHOSTTY_VT", path);
    }
    let mut child = worker.spawn().unwrap();
    let timeout = Instant::now() + Duration::from_secs(20);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() >= timeout {
            let _ = child.kill();
            child.wait().unwrap();
            panic!("PTY worker timed out");
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    sandbox.close().unwrap();
    assert!(status.success(), "PTY worker: {status}");
}

// No startup files, command evaluation or input echo. Wait for an explicit
// final acknowledgement so the last output cannot race child exit.
const SCRIPT: &str = r#"
set -eu
test -t 0 && test -t 1 && test -t 2 || exit 41
test "$(pwd -P)" = "${HOME%/*}/project"
test -d "$HOME"
stty -echo
printf 'ready:%s:%s\n' "$PROBE" "$(stty size)"
IFS= read -r line
printf '\033[32mreceived:%s\033[0m\n' "$line"
IFS= read -r line
test "$line" = size
printf 'size:%s\n' "$(stty size)"
if test "$1" = vt; then
    printf '\033[7;3H\033[6n'
    IFS= read -r report
    test "$report" = "$(printf '\033[7;3R')"
    printf 'cursor-ok\n'
fi
IFS= read -r line
test "$line" = finish
exit 23
"#;

fn exercise() {
    assert!(!Path::new("/.flatpak-info").exists(), "no host spawning");
    let mut vt = std::env::var_os("NEOISM_GHOSTTY_VT").map(|_| {
        ghostty::Vt::new(80, 24, &ghostty::Colors {
            palette: [0; 16], fg: 0xffffff, bg: 0,
        }).unwrap()
    });
    let root = std::env::current_dir().unwrap();
    // env resets argv[0] before sh (macOS PTY spawn uses a login argv[0]).
    let mut pty = PtySession::spawn(PtySessionConfig {
        shell: Some("/usr/bin/env".into()),
        args: vec![
            "-i".into(), "PATH=/usr/bin:/bin".into(),
            format!("HOME={}", root.join("home").display()),
            format!("TMPDIR={}", root.join("tmp").display()),
            "PROBE=isolated".into(), "/bin/sh".into(), "-c".into(), SCRIPT.into(),
            "fixture".into(), if vt.is_some() { "vt" } else { "raw" }.into(),
        ],
        cwd: Some(root.join("project")),
        env: vec![], cols: 80, rows: 24,
    }).expect("spawn workspace PTY");
    let deadline = Instant::now() + Duration::from_secs(10);
    for (marker, input) in [
        ("ready:isolated:24 80", "two words\n"),
        ("received:two words", "size\n"),
        ("size:37 101", "finish\n"),
    ] {
        let mut output = Vec::new();
        let mut buf = [0; 512];
        let mut answered = false;
        loop {
            assert!(Instant::now() < deadline && output.len() < 8192,
                "waiting for {marker}: {:?}", String::from_utf8_lossy(&output));
            let n = match pty.read(&mut buf) {
                Ok(n) => n,
                Err(e) if e.kind() == ErrorKind::WouldBlock => 0,
                Err(e) => panic!("PTY read: {e}"),
            };
            if n == 0 {
                assert_eq!(pty.exit_code(), None, "early exit before {marker}");
                std::thread::sleep(Duration::from_millis(5));
                continue;
            }
            output.extend_from_slice(&buf[..n]);
            if let Some(vt) = &mut vt {
                let reply = vt.write(&buf[..n]);
                if !reply.is_empty() {
                    assert_eq!(reply, b"\x1b[7;3R");
                    assert_eq!(pty.write_reply(&reply).unwrap(), reply.len());
                    assert_eq!(pty.write(b"\n").unwrap(), 1); // canonical read delimiter
                    answered = true;
                }
            }
            let text = String::from_utf8_lossy(&output);
            if text.contains(marker) && (input != "finish\n" || vt.is_none()
                || (answered && text.contains("cursor-ok"))) {
                break;
            }
        }
        if let Some(vt) = &mut vt {
            let screen = vt.viewport().unwrap();
            assert!(screen.rows.iter().any(|row| ghostty::row_text(row).contains(marker)),
                "missing from Rune viewport: {marker}");
        }
        if input == "size\n" {
            pty.resize(101, 37).unwrap();
            if let Some(vt) = &mut vt {
                assert!(vt.resize(101, 37, (8, 16)));
            }
        }
        assert_eq!(pty.write(input.as_bytes()).unwrap(), input.len());
    }
    while pty.exit_code().is_none() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    use std::os::unix::process::ExitStatusExt;
    let status = std::process::ExitStatus::from_raw(pty.exit_code().expect("PTY exit timeout"));
    assert_eq!(status.code(), Some(23));
    pty.close();
    println!("PTY interaction passed (Rune VT: {})", vt.is_some());
}