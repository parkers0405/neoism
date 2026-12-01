//! Thin standalone daemon entrypoint; desktop Fast children use the same runner.
fn main() -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(target_os = "macos")]
    {
        let mut args = std::env::args_os();
        if let Some(program) = args.next() {
            if args.next().is_some_and(|arg| arg == "--neoism-macos-local-bootstrap") {
                let directory = args.next().ok_or("missing local daemon working directory")?;
                let log = args.next().ok_or("missing local daemon log path")?;
                std::env::set_current_dir(directory)?;
                if !log.is_empty() {
                    use std::os::fd::AsRawFd;
                    // LaunchServices does not inherit the frontend's open file descriptors.
                    if let Ok(log) = std::fs::OpenOptions::new().create(true).append(true).open(log) {
                        for fd in [libc::STDOUT_FILENO, libc::STDERR_FILENO] {
                            unsafe { libc::dup2(log.as_raw_fd(), fd) };
                        }
                    }
                }
                // Register the hidden app with LaunchServices and keep its Mach event loop
                // running. Otherwise NSWorkspace returns a handle without a live process ID.
                let app = objc2_app_kit::NSApplication::sharedApplication(
                    objc2::MainThreadMarker::new().expect("daemon runs on the main thread"),
                );
                let args: Vec<_> = std::iter::once(program).chain(args).collect();
                std::thread::spawn(move || {
                    match neoism_workspace_daemon::standalone::run_standalone_from(args) {
                        Ok(()) => std::process::exit(0),
                        Err(err) => {
                            eprintln!("Workspace daemon failed: {err}");
                            std::process::exit(1);
                        }
                    }
                });
                app.run();
                return Ok(());
            }
        }
    }
    neoism_workspace_daemon::standalone::run_standalone_from(std::env::args_os())
}
