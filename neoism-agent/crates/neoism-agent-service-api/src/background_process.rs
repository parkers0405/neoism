//! Background helpers only; never use this for an interactive PTY shell.

use std::ffi::OsStr;
use std::process::Command;

#[cfg(windows)]
const HIDDEN_CONSOLE: u32 = windows_sys::Win32::System::Threading::CREATE_NO_WINDOW
    | windows_sys::Win32::System::Threading::CREATE_NEW_PROCESS_GROUP;

/// Match the desktop/workspace-daemon background-command protocol when hosted
/// by the GUI. Standalone servers and test executables launch directly with the
/// same hide mask: they do not implement the GUI's internal dispatch argument.
pub fn command(program: impl AsRef<OsStr>) -> Command {
    #[cfg(windows)]
    {
        command_for_host(
            program.as_ref(),
            &std::env::current_exe().unwrap_or_default(),
        )
    }
    #[cfg(not(windows))]
    Command::new(program)
}

#[cfg(windows)]
fn command_for_host(program: &OsStr, executable: &std::path::Path) -> Command {
    use std::os::windows::process::CommandExt;

    let mut command = if executable
        .file_name()
        .and_then(OsStr::to_str)
        .is_some_and(|name| name.eq_ignore_ascii_case("neoism.exe"))
    {
        let mut command = Command::new(executable);
        command
            .arg("--neoism-internal-background-command")
            .arg(program);
        command
    } else {
        Command::new(program)
    };
    command.creation_flags(HIDDEN_CONSOLE);
    command
}
