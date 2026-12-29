use std::{env, path::Path, process::Command};

use anyhow::{ensure, Context};

pub(super) fn launch() -> anyhow::Result<()> {
    // Docker exec inherits the container configuration, not PID 1's derived token.
    let packaged = Path::new("/opt/neoism/setup-tui/credential.sh").is_file();
    let mode = env::var_os("NEOISM_AGENT_MODE");
    ensure!(
        (mode.is_none() && !packaged || mode.as_deref() == Some("standalone".as_ref()))
            && env::var_os("NEOISM_AGENT_WORKER_BOOTSTRAP").is_none()
            && env::var_os("NEOISM_AGENT_WORKER_VERIFICATION_KEY_FILE").is_none(),
        "setup is only available in standalone mode"
    );

    let mut command = if packaged {
        ensure!(
            env::var_os("NEOISM_AGENT_TOKEN").is_none(),
            "use NEOISM_INSTANCE_PASSWORD instead of NEOISM_AGENT_TOKEN"
        );
        let first = env::var("NEOISM_FIRST_RUN").as_deref() == Ok("1");
        let password = env::var_os("NEOISM_INSTANCE_PASSWORD").unwrap_or_default();
        let mut sh = Command::new("/bin/sh");
        sh.current_dir("/opt/neoism/setup-tui")
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("NEOISM_INSTANCE_PASSWORD", password)
            .env("NEOISM_AGENT_MODE", "standalone")
            .env("NEOISM_FIRST_RUN", if first { "1" } else { "0" })
            .env(
                "NEOISM_INSTANCE_URL",
                env::var_os("NEOISM_INSTANCE_URL").unwrap_or_default(),
            )
            .args([
                "-ec",
                "if [ \"$NEOISM_FIRST_RUN\" != 1 ] || [ -f /var/lib/neoism/state/instance-token ]; then . ./credential.sh; fi; unset NEOISM_INSTANCE_PASSWORD; exec /usr/local/bin/bun \"$@\"",
                "setup",
            ]);
        sh
    } else {
        let app = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../setup-tui");
        ensure!(
            app.join("src/index.ts").is_file(),
            "setup requires the setup-tui source checkout or standalone Docker image"
        );
        let mut bun = Command::new("bun");
        bun.current_dir(app)
            .env_clear()
            .env("PATH", env::var_os("PATH").unwrap_or_default())
            .env(
                "NEOISM_AGENT_TOKEN",
                env::var_os("NEOISM_AGENT_TOKEN")
                    .context("local setup requires NEOISM_AGENT_TOKEN")?,
            );
        bun
    };

    // Don't inherit proxy, endpoint, Bun preload or workspace dotenv settings.
    for name in ["TERM", "COLORTERM", "LANG", "LC_ALL", "NO_COLOR"] {
        if let Some(value) = env::var_os(name) {
            command.env(name, value);
        }
    }
    command.args(["--no-install", "--no-env-file", "./src/index.ts"]);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        Err(command.exec()).context("cannot start setup; check that Bun is installed")
    }
    #[cfg(not(unix))]
    {
        let status = command.status().context("cannot start setup with Bun")?;
        ensure!(status.success(), "setup exited with {status}");
        Ok(())
    }
}
