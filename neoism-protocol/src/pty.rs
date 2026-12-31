//! PTY session wire messages.

/// A block-composer host owns the prompt; a grid host displays the shell's
/// actual prompt. Missing presentation retains the original block protocol.
#[derive(Debug,Clone,Copy,Default,PartialEq,Eq,serde::Serialize,serde::Deserialize)]
#[serde(rename_all="snake_case")]
pub enum Presentation { #[default] Blocks, Grid }

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum ClientMessage {
    /// Read-only readiness of the fixed set of external harnesses on this host.
    GetHarnessStatus {},
    /// Host completion; cursor is a UTF-8 byte offset, not a character index.
    /// Requires an existing attachment and PTY execution authorization.
    CompleteTerminal { session_id: String, line: String, cursor: u32 },
    CreatePty {
        cwd: Option<String>,
        cols: u16,
        rows: u16,
        /// Optional explicit shell path. Falls back to `$SHELL` (then
        /// `/bin/sh`) when omitted. `#[serde(default)]` keeps every
        /// pre-existing `CreatePty` envelope on the wire valid — the
        /// daemon's `SessionRegistry::create` already handles `None`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        shell: Option<String>,
        /// Arguments for the requested shell, passed as argv (never shell text).
        /// Omission preserves the daemon's existing interactive defaults.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        shell_args: Option<Vec<String>>,
        #[serde(default,skip_serializing_if="Option::is_none")]
        presentation: Option<Presentation>,
    },
    /// Explicit user intent; never implied by workspace-root metadata.
    /// The string request_id is independent of the service-envelope numeric id.
    /// Reply on the requesting connection only, never via output broadcasts.
    /// Unsupported/busy/unauthorized hosts must fail without writing PTY bytes;
    /// generic Ack is not a cwd confirmation. An empty directory cancels the
    /// exact request_id on the requesting connection; an already-dispatched cd
    /// still reports its real cwd result before input may resume.
    /// Daemon-managed integrated bash/zsh shells support live changes on Linux
    /// and macOS. The existing shell/session is retained; busy requests wait for
    /// a verified prompt, and success requires an OS-observed matching cwd.
    ChangeTerminalDirectory {
        session_id: String,
        directory: String,
        request_id: String,
    },
    PtyInput {
        session_id: String,
        bytes: Vec<u8>,
    },
    Resize {
        session_id: String,
        cols: u16,
        rows: u16,
    },
    ClosePty {
        session_id: String,
    },
    /// Attach to a live session: returns `PtyCreated` with actual shell
    /// metadata even if scrollback is empty, followed by retained output as
    /// a `PtyOutput` reply on this connection only. Used for adoption and
    /// reconnect so the terminal need not wait for fresh output.
    AttachPty {
        session_id: String,
        /// Next absolute output byte the client needs. `None` requests all
        /// retained history (initial adoption / legacy clients).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cursor: Option<u64>,
    },
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum ServerMessage {
    HarnessStatuses {
        statuses: Vec<HarnessStatus>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host_os: Option<String>,
    },
    TerminalCompletions {
        session_id: String,
        line: String,
        cursor: u32,
        entries: Vec<TerminalCompletion>,
        provider: String,
    },
    /// Correlated control acknowledgment. This is carried inside a
    /// `PtyReply` service envelope; the envelope's request id identifies the
    /// operation. It keeps successful input/resize requests from lingering in
    /// a reconnect replay queue without inventing a fake output event.
    Ack,
    /// Only emitted after host-observed cwd confirmation, never on write alone.
    TerminalDirectoryChanged {
        session_id: String,
        request_id: String,
        directory: String,
    },
    TerminalDirectoryChangeFailed {
        session_id: String,
        request_id: String,
        message: String,
    },
    PtyCreated {
        session_id: String,
        /// Echoes the actual spawn mode. Grid clients must not assume an old
        /// server honored a request field it did not understand.
        #[serde(default,skip_serializing_if="Option::is_none")]
        presentation: Option<Presentation>,
        /// Actual spawned program, replayed on attach. Never infer from the client OS.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        shell: Option<String>,
        /// Absolute daemon workspace root for this PTY. Older daemons
        /// omitted this, so clients must treat `None` as unknown.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workspace_root: Option<String>,
    },
    PtyOutput {
        session_id: String,
        bytes: Vec<u8>,
        /// Absolute offset of `bytes[0]`. Missing only when talking to an
        /// older daemon, in which case clients must retain legacy behavior.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        offset: Option<u64>,
    },
    PtyClosed {
        session_id: String,
        exit_code: Option<i32>,
    },
    /// Daemon-tracked working directory of a live PTY's foreground
    /// process group. Pushed unsolicited whenever the shell's cwd
    /// changes — the daemon polls `/proc/<pgrp>/cwd` (the same source the
    /// desktop reads in-process). This updates only that terminal's observed
    /// cwd/composer prefix; it must not publish or rebase the workspace root.
    /// Added after `PtyClosed`, so older clients that don't
    /// know the variant simply ignore it.
    SessionCwd {
        session_id: String,
        cwd: String,
    },
    /// Foreground program for a live PTY, updated when its process group changes.
    SessionProgram {
        session_id: String,
        program: String,
    },
    Error {
        message: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct HarnessStatus {
    pub id: String,
    pub installed: bool,
    pub auth: HarnessAuth,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HarnessAuth { SignedIn, SignedOut, Unknown }

/// `value` replaces the FULL input line (including its preserved suffix).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct TerminalCompletion {
    pub value: String,
    pub label: String,
    #[serde(default)]
    pub detail: String,
    /// command/directory/file/option/argument/branch/remote/script/alias/function/variable
    pub kind: String,
}
