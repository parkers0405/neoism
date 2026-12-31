use clap::{Parser, Subcommand};
use neoism_agent_server::ServerOptions;
use tracing_subscriber::EnvFilter;

mod acp;
mod chat;
mod chat_blockers;
mod chat_command_handlers;
mod chat_commands;
mod chat_diff;
mod chat_header;
mod chat_input;
mod chat_markdown;
mod chat_picker;
mod chat_render;
mod chat_session;
mod chat_sse;
mod chat_status;
mod chat_stream;
mod chat_terminal;
mod chat_tool_render;
mod chat_ui;
mod cli_commands;
mod cli_direct_commands;
mod cli_http;
mod model_ref;
mod setup;
mod web_launcher;
mod worker;

pub(crate) use cli_http::{
    get_and_print, normalize_server, post_and_print, print_json, redact_secrets,
    request_with_dir, response_json,
};
pub(crate) use model_ref::split_model_ref;

async fn termination_signal() {
    #[cfg(unix)]
    {
        let mut terminate = match tokio::signal::unix::signal(
            tokio::signal::unix::SignalKind::terminate(),
        ) {
            Ok(signal) => signal,
            Err(error) => {
                eprintln!("cannot install termination handler; retiring server: {error}");
                return;
            }
        };
        tokio::select! {
            result = tokio::signal::ctrl_c() => {
                if let Err(error) = result {
                    eprintln!("interrupt handler failed: {error}");
                }
            }
            _ = terminate.recv() => {}
        }
    }
    #[cfg(not(unix))]
    if let Err(error) = tokio::signal::ctrl_c().await {
        eprintln!("interrupt handler failed; retiring server: {error}");
    }
}

const DEFAULT_SERVER: &str = "http://127.0.0.1:4096";
pub(crate) const RESET: &str = "\x1b[0m";
pub(crate) const BOLD: &str = "\x1b[1m";
pub(crate) const DIM: &str = "\x1b[2m";
pub(crate) const ITALIC: &str = "\x1b[3m";
// Dark terminal palette (truecolor)
pub(crate) const PURPLE: &str = "\x1b[38;2;157;124;216m"; // #9d7cd8 accent
pub(crate) const RED: &str = "\x1b[38;2;224;108;117m"; // #e06c75 error
pub(crate) const ORANGE: &str = "\x1b[38;2;245;167;66m"; // #f5a742 warning
pub(crate) const GREEN: &str = "\x1b[38;2;127;216;143m"; // #7fd88f success
pub(crate) const CYAN: &str = "\x1b[38;2;92;156;245m"; // #5c9cf5 secondary blue
pub(crate) const YELLOW: &str = "\x1b[38;2;229;192;123m"; // #e5c07b
pub(crate) const WHITE: &str = "\x1b[38;2;238;238;238m"; // #eeeeee text
pub(crate) const CLEAR_LINE: &str = "\x1b[2K";

pub(crate) fn standalone_services() -> neoism_agent_service_api::AgentServices {
    neoism_agent_server::services_with_workspace_search(std::sync::Arc::new(
        neoism_agent_workspace_search_fff::FffWorkspaceSearchService::new(),
    ))
}
pub(crate) const SPINNER_FRAMES: &[&str] = &["■", "▣", "□", "▣"];

pub(crate) fn provider_id(provider: &serde_json::Value) -> String {
    provider
        .get("id")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_string()
}

#[derive(Debug, Parser)]
#[command(
    name = "neoism-agent",
    version,
    about = "Headless Neoism agent framework"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum DbCommand {
    /// Prune the event journal to the retention window and shrink the file.
    /// Quit Neoism first: the database must not be open elsewhere.
    Compact {
        /// Database file (defaults to the agent state directory).
        #[arg(long)]
        path: Option<std::path::PathBuf>,
        /// Keep journal events from the last N days (0 keeps all events).
        #[arg(long, default_value = "7")]
        retention_days: u64,
        /// Delete the pre-compaction copy after a verified swap.
        #[arg(long)]
        no_backup: bool,
    },
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Open standalone setup for the local Agent on 127.0.0.1:4096
    Setup,
    /// Print the canonical V2 OpenAPI document without starting a server.
    Openapi,
    /// Agent database maintenance.
    Db {
        #[command(subcommand)]
        command: DbCommand,
    },
    Serve {
        #[arg(long, default_value = "4096")]
        port: u16,
        #[arg(long, default_value = "127.0.0.1")]
        hostname: String,
        #[arg(long)]
        cors: Vec<String>,
        /// Require a built standalone GUI dist and serve it at /.
        #[arg(long)]
        web: bool,
        /// Controller-owned single-workspace bootstrap file; not mutable agent config.
        #[arg(
            long,
            env = "NEOISM_AGENT_WORKER_BOOTSTRAP",
            requires = "worker_verification_key_file",
            conflicts_with = "web"
        )]
        worker_bootstrap: Option<std::path::PathBuf>,
        /// Per-generation Ed25519 public verification key; controller keeps the private key.
        #[arg(
            long,
            env = "NEOISM_AGENT_WORKER_VERIFICATION_KEY_FILE",
            requires = "worker_bootstrap"
        )]
        worker_verification_key_file: Option<std::path::PathBuf>,
    },
    /// Open the standalone GUI, reusing an existing agent or serving locally.
    Web {
        /// Attach only to this agent origin; never start a replacement.
        #[arg(long)]
        server: Option<String>,
        #[arg(long, default_value = "4096")]
        port: u16,
        #[arg(long, default_value = "127.0.0.1")]
        hostname: String,
        #[arg(long)]
        no_open: bool,
    },
    Acp {
        #[arg(long, default_value = "4096")]
        port: u16,
        #[arg(long, default_value = "127.0.0.1")]
        hostname: String,
        #[arg(long)]
        server: Option<String>,
        #[arg(long)]
        cwd: Option<String>,
    },
    Run {
        message: Vec<String>,
        #[arg(long, default_value = DEFAULT_SERVER)]
        server: String,
        #[arg(long)]
        session: Option<String>,
        #[arg(long)]
        dir: Option<String>,
        #[arg(long)]
        provider: Option<String>,
        #[arg(long)]
        model: Option<String>,
        #[arg(long)]
        agent: Option<String>,
        #[arg(long)]
        variant: Option<String>,
    },
    Chat {
        #[arg(long, default_value = DEFAULT_SERVER)]
        server: String,
        #[arg(long)]
        session: Option<String>,
        #[arg(long)]
        dir: Option<String>,
        #[arg(long)]
        model: Option<String>,
        #[arg(long)]
        provider: Option<String>,
        #[arg(long)]
        agent: Option<String>,
        #[arg(long)]
        variant: Option<String>,
    },
    Doctor {
        #[arg(long, default_value = DEFAULT_SERVER)]
        server: String,
        #[arg(long)]
        dir: Option<String>,
    },
    Providers {
        #[arg(long, default_value = DEFAULT_SERVER)]
        server: String,
    },
    Models {
        provider: Option<String>,
        #[arg(long, default_value = DEFAULT_SERVER)]
        server: String,
        #[arg(long)]
        verbose: bool,
    },
    Auth {
        #[command(subcommand)]
        command: AuthCommand,
    },
    Mcp {
        #[command(subcommand)]
        command: McpCommand,
    },
    Session {
        #[command(subcommand)]
        command: SessionCommand,
    },
    Tool {
        #[command(subcommand)]
        command: ToolCommand,
    },
}

#[derive(Debug, Subcommand)]
enum AuthCommand {
    /// Connect any model provider, including remote/device OAuth.
    Login(neoism_agent_server::auth_cli::AuthLoginArgs),
    Methods {
        #[arg(long, default_value = DEFAULT_SERVER)]
        server: String,
    },
    Status {
        provider: String,
        #[arg(long, default_value = DEFAULT_SERVER)]
        server: String,
    },
    SetApi {
        provider: String,
        key: String,
        #[arg(long, default_value = DEFAULT_SERVER)]
        server: String,
    },
    Remove {
        provider: String,
        #[arg(long, default_value = DEFAULT_SERVER)]
        server: String,
    },
    #[command(name = "login-codex")]
    LoginCodex {
        #[arg(long, default_value = DEFAULT_SERVER)]
        server: String,
        #[arg(long)]
        browser: bool,
        #[arg(long)]
        no_wait: bool,
    },
}

#[derive(Debug, Subcommand)]
enum McpCommand {
    /// Authenticate an MCP server using a browser on this or another computer.
    Auth(neoism_agent_server::auth_cli::McpAuthArgs),
    Status {
        #[arg(long, default_value = DEFAULT_SERVER)]
        server: String,
        #[arg(long)]
        dir: Option<String>,
    },
    Connect {
        name: String,
        #[arg(long, default_value = DEFAULT_SERVER)]
        server: String,
        #[arg(long)]
        dir: Option<String>,
    },
    Disconnect {
        name: String,
        #[arg(long, default_value = DEFAULT_SERVER)]
        server: String,
        #[arg(long)]
        dir: Option<String>,
    },
    Tools {
        name: String,
        #[arg(long, default_value = DEFAULT_SERVER)]
        server: String,
        #[arg(long)]
        dir: Option<String>,
    },
    Resources {
        name: String,
        #[arg(long, default_value = DEFAULT_SERVER)]
        server: String,
        #[arg(long)]
        dir: Option<String>,
    },
    Prompts {
        name: String,
        #[arg(long, default_value = DEFAULT_SERVER)]
        server: String,
        #[arg(long)]
        dir: Option<String>,
    },
    AuthStart {
        name: String,
        #[arg(long, default_value = DEFAULT_SERVER)]
        server: String,
        #[arg(long)]
        dir: Option<String>,
    },
    AuthFinish {
        name: String,
        code: String,
        #[arg(long, default_value = DEFAULT_SERVER)]
        server: String,
        #[arg(long)]
        dir: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
enum SessionCommand {
    List {
        #[arg(long, default_value = DEFAULT_SERVER)]
        server: String,
        #[arg(long)]
        dir: Option<String>,
    },
    Get {
        id: String,
        #[arg(long, default_value = DEFAULT_SERVER)]
        server: String,
    },
    Messages {
        id: String,
        #[arg(long, default_value = DEFAULT_SERVER)]
        server: String,
        #[arg(long)]
        limit: Option<usize>,
    },
    Undo {
        id: String,
        #[arg(long, default_value = DEFAULT_SERVER)]
        server: String,
    },
    Redo {
        id: String,
        #[arg(long, default_value = DEFAULT_SERVER)]
        server: String,
    },
    Abort {
        id: String,
        #[arg(long, default_value = DEFAULT_SERVER)]
        server: String,
    },
}

#[derive(Debug, Subcommand)]
enum ToolCommand {
    List {
        #[arg(long, default_value = DEFAULT_SERVER)]
        server: String,
        #[arg(long)]
        dir: Option<String>,
    },
    Ids {
        #[arg(long, default_value = DEFAULT_SERVER)]
        server: String,
        #[arg(long)]
        dir: Option<String>,
    },
    Exec {
        id: String,
        #[arg(long, default_value = DEFAULT_SERVER)]
        server: String,
        #[arg(long)]
        dir: Option<String>,
        #[arg(long, default_value = "{}")]
        args: String,
    },
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let default_filter = if std::env::var_os("NEOISM_AGENT_PERF_LOG").is_some() {
        "neoism_agent=info,neoism_agent::perf=trace,tower_http=info"
    } else {
        "neoism_agent=info,tower_http=warn"
    };
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new(default_filter)),
        )
        .with_writer(std::io::stderr)
        .init();
    match Cli::parse().command {
        Command::Setup => setup::launch()?,
        Command::Db { command: DbCommand::Compact { path, retention_days, no_backup } } => {
            let path = path.unwrap_or_else(neoism_agent_server::db_maintenance::default_database_path);
            let retention = (retention_days > 0)
                .then(|| std::time::Duration::from_secs(retention_days * 24 * 60 * 60));
            eprintln!("compacting {} ...", path.display());
            let report = neoism_agent_server::db_maintenance::compact_database(
                &path,
                retention,
                !no_backup,
            )
            .await?;
            let gib = |bytes: u64| bytes as f64 / (1024.0 * 1024.0 * 1024.0);
            println!(
                "pruned {} journal events; {:.2} GiB -> {:.2} GiB",
                report.pruned_events,
                gib(report.bytes_before),
                gib(report.bytes_after)
            );
            if let Some(backup) = report.backup {
                println!("previous database kept at {} (delete it once Neoism works)", backup.display());
            }
        }
        Command::Openapi => {
            use std::io::Write;
            let stdout = std::io::stdout();
            let mut output = stdout.lock();
            serde_json::to_writer_pretty(
                &mut output,
                &neoism_agent_server::canonical_openapi(),
            )?;
            writeln!(output)?;
        }
        Command::Serve {
            port,
            hostname,
            cors,
            web,
            worker_bootstrap,
            worker_verification_key_file,
        } => {
            let services =
                worker::services(worker_bootstrap, worker_verification_key_file)?;
            let options = ServerOptions {
                hostname: hostname.clone(),
                port,
                cors,
            };
            let gui = if web {
                Some(neoism_agent_server::gui::GuiRoot::discover()?)
            } else {
                None
            };
            neoism_agent_server::listen_with_gui_and_shutdown(
                options,
                services,
                gui,
                termination_signal(),
            )
            .await?;
        }
        Command::Web {
            server,
            hostname,
            port,
            no_open,
        } => {
            web_launcher::run(server, hostname, port, no_open).await?;
        }
        Command::Acp {
            port,
            hostname,
            server,
            cwd,
        } => acp::acp(hostname, port, server, cwd).await?,
        Command::Run {
            message,
            server,
            session,
            dir,
            provider,
            model,
            agent,
            variant,
        } => {
            cli_direct_commands::run(
                server,
                session,
                dir,
                provider,
                model,
                agent,
                variant,
                message.join(" "),
            )
            .await?
        }
        Command::Chat {
            server,
            session,
            dir,
            model,
            provider,
            agent,
            variant,
        } => chat::chat(server, session, dir, provider, model, agent, variant).await?,
        Command::Doctor { server, dir } => {
            cli_direct_commands::doctor(server, dir).await?
        }
        Command::Providers { server } => {
            get_and_print(server, "/v2/providers", None, false).await?
        }
        Command::Models {
            provider,
            server,
            verbose,
        } => cli_direct_commands::models(server, provider, verbose).await?,
        Command::Auth { command } => cli_commands::auth(command).await?,
        Command::Mcp { command } => cli_commands::mcp(command).await?,
        Command::Session { command } => cli_commands::session(command).await?,
        Command::Tool { command } => cli_commands::tool(command).await?,
    }
    Ok(())
}
