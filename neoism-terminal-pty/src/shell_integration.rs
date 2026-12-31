//! Native shell startup hooks shared by local desktop and daemon PTYs.
use base64::Engine;

/// Frame cmd's expanded prompt without changing its visible text. cmd has no
/// dependable pre-exec/status hook: each newly printed prompt supplies D/A/B,
/// and D intentionally omits an exit code. ST is expressible using PROMPT's
/// `$E` escape; BEL is not. Explicit /C, /K and batch invocations are untouched.
/// The lifecycle prefix lives on its own prompt row (`$_`): cmd's line editor
/// can replay the editable prompt row while echoing/wrapping a submission. An
/// inline D would falsely finish that command, as verified under Wine. The
/// user's original prompt text follows unchanged on the editable row. As in
/// normal cmd, /Q, echo-off or a later PROMPT replacement can suppress prompts.
pub fn cmd_prompt(
    program: &str,
    args: &[String],
    original: Option<&str>,
) -> Option<String> {
    let name = program.rsplit(['/', '\\']).next()?.to_ascii_lowercase();
    if !matches!(name.as_str(), "cmd" | "cmd.exe")
        || args.iter().any(|arg| {
            let arg = arg.to_ascii_lowercase();
            !arg.starts_with('/') || arg.starts_with("/c") || arg.starts_with("/k")
        })
    {
        return None;
    }
    const PREFIX: &str = r"$e]133;D$e\$e]133;A$e\$_";
    const SUFFIX: &str = r"$e]133;B$e\";
    let prompt = original.filter(|value| !value.is_empty()).unwrap_or("$P$G");
    if prompt.starts_with(PREFIX) && prompt.ends_with(SUFFIX) {
        return Some(prompt.to_owned());
    }
    Some(format!("{PREFIX}{prompt}{SUFFIX}"))
}

/// Apply only to the child environment, treating Windows variable names as
/// case-insensitive. Called at the native spawn boundary so neither daemon
/// prepared sessions nor desktop factories can accidentally bypass the hook.
pub fn apply_cmd_prompt_env(
    program: &str,
    args: &[String],
    env: &mut Vec<(String, String)>,
) {
    let original = env
        .iter()
        .rev()
        .find(|(key, _)| key.eq_ignore_ascii_case("PROMPT"))
        .map(|(_, value)| value.clone())
        .or_else(|| {
            std::env::vars()
                .find(|(key, _)| key.eq_ignore_ascii_case("PROMPT"))
                .map(|(_, value)| value)
        });
    if let Some(prompt) = cmd_prompt(program, args, original.as_deref()) {
        env.retain(|(key, _)| !key.eq_ignore_ascii_case("PROMPT"));
        env.push(("PROMPT".into(), prompt));
    }
}

/// Append an interactive PowerShell hook after normal profile loading. Other
/// shells retain their configured arguments unchanged (the caller gets None).
pub fn powershell_args(program: &str, args: &[String]) -> Option<Vec<String>> {
    let name = program.rsplit(['/', '\\']).next()?.to_ascii_lowercase();
    if !matches!(
        name.as_str(),
        "pwsh" | "pwsh.exe" | "powershell" | "powershell.exe"
    ) {
        return None;
    }
    // A command/file invocation is not an interactive profile startup. Do not
    // append a second command or change the meaning of the user's argv.
    if args.iter().any(|arg| {
        let arg = arg.trim_start_matches('-').to_ascii_lowercase();
        matches!(
            arg.as_str(),
            "c" | "command"
                | "commandwithargs"
                | "f"
                | "file"
                | "e"
                | "ec"
                | "enc"
                | "encodedcommand"
                | "noninteractive"
                | "noni"
        )
    }) {
        return None;
    }
    let profile_script = r##"# Neoism block-shell integration for PowerShell. Run via
# `-NoExit -EncodedCommand` AFTER the user's own $PROFILE ran, mirroring the
# unix zsh/bash/fish rc wrappers: every prompt is framed with OSC 133
# marks so the block UI can segment command output, and OSC 7 reports
# the cwd for tab-cwd / workspace re-rooting.
# Terminate OSC with ST (ESC backslash), not BEL. The Windows console
# transport can consume BEL as a bell rather than forward it, leaving
# unterminated OSC 133 on the PTY (reproduced with pwsh 7.4 under Wine).
# This affects both returned prompt strings and [Console]::Write.
$Global:__NeoismOriginalPrompt = $function:prompt
$Global:__NeoismExecutable = (Get-Command neoism -CommandType Application -ErrorAction Ignore).Source
function Global:neoism {
    if (($args.Count -gt 0) -and ($args[0] -eq 'cd')) {
        if ($args.Count -gt 2) { Write-Error 'usage: neoism cd [directory]'; return }
        try {
            if ($args.Count -eq 1) { Set-Location $HOME -ErrorAction Stop }
            elseif ($args[1] -eq '-') { Set-Location -Path '-' -ErrorAction Stop }
            else { Set-Location -LiteralPath $args[1] -ErrorAction Stop }
        } catch { Write-Error $_; return }
        $__neoism_cwd = $ExecutionContext.SessionState.Path.CurrentLocation.ProviderPath.Replace('\', '/').Replace(' ', '%20')
        [Console]::Write("$([char]27)]7;file:///$__neoism_cwd$([char]27)\")
    } elseif ($Global:__NeoismExecutable) {
        & $Global:__NeoismExecutable @args
    }
}

function Global:prompt {
    # $? / $LASTEXITCODE describe the command that just finished; read
    # them before anything in this function can clobber them.
    $__neoism_exit = if ($Global:?) {
        0
    } elseif (($null -ne $Global:LASTEXITCODE) -and ($Global:LASTEXITCODE -ne 0)) {
        $Global:LASTEXITCODE
    } else {
        1
    }
    # OSC 7 cwd: file:///C:/... with forward slashes and
    # percent-encoded spaces. Skipped on non-filesystem providers
    # (a registry drive has no cwd a terminal could re-root to).
    $__neoism_out = ''
    $__neoism_loc = $ExecutionContext.SessionState.Path.CurrentLocation
    if ($__neoism_loc.Provider.Name -eq 'FileSystem') {
        $__neoism_cwd = $__neoism_loc.ProviderPath.Replace('\', '/').Replace(' ', '%20')
        $__neoism_out += "$([char]27)]7;file:///$__neoism_cwd$([char]27)\"
    }
    # D;<exit> closes the PREVIOUS command's block, then A <prompt
    # text> B frame the new prompt; C marks command acceptance.
    $__neoism_out += "$([char]27)]133;D;$__neoism_exit$([char]27)\"
    $__neoism_out += "$([char]27)]133;A$([char]27)\"
    $__neoism_out += if ($null -ne $Global:__NeoismOriginalPrompt) {
        $Global:__NeoismOriginalPrompt.Invoke()
    } else {
        "PS $($ExecutionContext.SessionState.Path.CurrentLocation)$('>' * ($NestedPromptLevel + 1)) "
    }
    $__neoism_out += "$([char]27)]133;B$([char]27)\"
    $__neoism_out
}

# C (command pre-exec) needs a command-accepted hook, which only
# PSReadLine's PSConsoleHostReadLine provides. Wrap it when present;
# without PSReadLine the C mark is skipped and D/A/B still frame the
# blocks.
if ($null -ne (Get-Command PSConsoleHostReadLine -ErrorAction Ignore)) {
    $Global:__NeoismOriginalReadLine = $function:PSConsoleHostReadLine
    function Global:PSConsoleHostReadLine {
        $__neoism_line = & $Global:__NeoismOriginalReadLine
        [Console]::Write("$([char]27)]133;C$([char]27)\")
        $__neoism_line
    }
}
"##;

    // PowerShell's encoded commands are UTF-16LE. Keeping the integration
    // inline avoids execution-policy checks on a generated .ps1 file.
    let encoded_profile = base64::engine::general_purpose::STANDARD.encode(
        profile_script
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<_>>(),
    );
    let mut args = args.to_vec();
    if !args.iter().any(|arg| arg.eq_ignore_ascii_case("-NoExit")) {
        args.push("-NoExit".to_string());
    }
    args.push("-EncodedCommand".to_string());
    args.push(encoded_profile);
    Some(args)
}
