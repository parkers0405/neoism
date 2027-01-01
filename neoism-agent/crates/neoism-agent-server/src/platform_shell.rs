use std::path::{Path, PathBuf};

use base64::Engine;
use tokio::process::Command;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ShellKind {
    // Never constructed on Windows, but the variant stays ungated so
    // cross-platform match arms compile on every target.
    Posix,
    PowerShell,
    Cmd,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ShellRuntime {
    kind: ShellKind,
    program: PathBuf,
}

impl ShellRuntime {
    pub(crate) fn resolve(services: &neoism_agent_service_api::AgentServices) -> Self {
        resolve(services)
    }

    pub(crate) fn kind(&self) -> ShellKind {
        self.kind
    }

    pub(crate) fn program(&self) -> &Path {
        &self.program
    }

    pub(crate) fn display_name(&self) -> &'static str {
        match self.kind {
            ShellKind::Posix => "shell",
            ShellKind::PowerShell => "PowerShell",
            ShellKind::Cmd => "Command Prompt",
        }
    }

    pub(crate) fn apply_command(
        &self,
        process: &mut Command,
        command: &str,
        login: bool,
    ) {
        process.args(self.command_args(command, login));
    }

    pub(crate) fn command_args(&self, command: &str, login: bool) -> Vec<String> {
        match self.kind {
            ShellKind::Posix => {
                vec![
                    if login { "-lc" } else { "-c" }.to_string(),
                    command.to_string(),
                ]
            }
            ShellKind::PowerShell => {
                // `-Command` goes through CreateProcess quoting, which eats JSON
                // quotes/braces. `-EncodedCommand` is UTF-16LE base64 of the
                // script, matching the interactive PTY hook, without `-NoExit`.
                let script = format!(
                    "$OutputEncoding = [Console]::OutputEncoding = [Text.UTF8Encoding]::new($false); {command}"
                );
                vec![
                    "-NoLogo".to_string(),
                    "-NoProfile".to_string(),
                    "-NonInteractive".to_string(),
                    "-ExecutionPolicy".to_string(),
                    "Bypass".to_string(),
                    "-EncodedCommand".to_string(),
                    encode_powershell_command(&script),
                ]
            }
            ShellKind::Cmd => {
                vec![
                    "/d".to_string(),
                    "/s".to_string(),
                    "/c".to_string(),
                    format!("chcp 65001>nul & {command}"),
                ]
            }
        }
    }
}

fn encode_powershell_command(script: &str) -> String {
    base64::engine::general_purpose::STANDARD.encode(
        script
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<_>>(),
    )
}

fn resolve(services: &neoism_agent_service_api::AgentServices) -> ShellRuntime {
    #[cfg(windows)]
    {
        for (name, kind) in [
            ("pwsh.exe", ShellKind::PowerShell),
            ("powershell.exe", ShellKind::PowerShell),
            ("cmd.exe", ShellKind::Cmd),
        ] {
            if let Some(program) = resolve_command(services, name) {
                return ShellRuntime { kind, program };
            }
        }
        return ShellRuntime {
            kind: ShellKind::Cmd,
            program: std::env::var_os("COMSPEC")
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("cmd.exe")),
        };
    }

    #[cfg(not(windows))]
    {
        ShellRuntime {
            kind: ShellKind::Posix,
            program: std::env::var_os("SHELL")
                .filter(|value| !value.is_empty())
                .and_then(|value| resolve_command(services, &value.to_string_lossy()))
                .unwrap_or_else(|| PathBuf::from("/bin/sh")),
        }
    }
}

pub(crate) fn resolve_command(
    services: &neoism_agent_service_api::AgentServices,
    name: &str,
) -> Option<PathBuf> {
    let request = neoism_agent_service_api::ExecutableRequest::new(
        name,
        neoism_agent_service_api::ExecutablePurpose::PlatformShell,
    );
    services
        .executables
        .resolve(&request)
        .ok()
        .map(|result| result.path)
}

pub(crate) fn program() -> String {
    resolve(&crate::standard_services())
        .program()
        .to_string_lossy()
        .into_owned()
}
