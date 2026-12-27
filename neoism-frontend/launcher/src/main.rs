//! Development entrypoint. Installed releases run Rune directly.
use std::{path::PathBuf, process::Command};
fn main() {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.iter().any(|arg| arg == "--version" || arg == "-V") {
        println!("Neoism {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    if args.iter().any(|arg| arg == "--help" || arg == "-h") {
        println!("Neoism Rune client\n\nUsage: neoism [OPTIONS] [PATH]\n\n  --working-dir DIR   Open a workspace\n  --daemon URL        Attach to a remote daemon\n  --new-window        Start a fresh window");
        return;
    }
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut command = Command::new("bash");
    command.arg(root.join("scripts/dev-neoism.sh")).args(["dev", "--"]).args(args);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let error = command.exec();
        eprintln!("Unable to launch Neoism: {error}");
        std::process::exit(1);
    }
    #[cfg(not(unix))]
    match command.status() {
        Ok(status) => std::process::exit(status.code().unwrap_or(1)),
        Err(error) => {
            eprintln!("Unable to launch Neoism: {error}");
            std::process::exit(1);
        }
    }
}
