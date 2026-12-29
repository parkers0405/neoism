# Neoism terminal setup

Use this OpenTUI menu to administer one standalone Agent. Rune is the chat client. The menu does not start a web UI, grant remote desktop access, or configure signed workers.

## Try it on macOS

With Neoism installed in `/Applications/Neoism.app`, run `./target/neoism-setup` from the repository root. To build or refresh the preview with Bun 1.5.0:

```sh
cd neoism-agent/setup-tui
bun install --frozen-lockfile
bun build --compile ./src/play.ts --outfile ../../target/neoism-setup
../../target/neoism-setup
```

The preview starts a separate Agent on a free loopback port. It keeps its workspace, settings and port in `~/Library/Application Support/Neoism Setup Preview`. Do not start two previews using that profile. Quit with `q` on the main menu to stop the preview Agent. Unlike the preview, a Docker Agent keeps running when you close setup.

On first launch enter an instance name and confirm a password. Choose **Local** to try the preview on this Mac. The Agent starts after setup. The ready screen offers **Connect a provider** or **Finish setup**. Press `Ctrl+Y` to copy the address or `Ctrl+G` for a URL-only QR code. Leave the preview running. In Rune, select **Pair > Instance**, enter a display name, the address shown and your password, then choose **Connect**. **Pairing** shows the saved name and address later.

Run `./target/neoism-setup --wizard` to try a fresh temporary profile without replacing your normal settings. Use the command without `--wizard` for persistent setup. SSH and HTTPS choices set the displayed address only; they do not create a tunnel or proxy. See [Docker first run](../../packaging/cloud-worker/README.md#interactive-first-run).

## Administer a running container

See [Docker startup and connection examples](../../packaging/cloud-worker/README.md#choose-the-rune-address) for local Docker, an SSH tunnel, or an Azure VM with HTTPS. Run this on the Docker host, directly or over SSH:

```sh
docker exec -it rune-agent neoism-agent setup
```

Use the arrow keys and Enter to navigate, Esc to go back and `r` on the main menu to refresh. `Ctrl+C` exits. The animated wordmark uses a compact layout on smaller terminals.

| Menu | What you can do |
| --- | --- |
| Providers | Type to filter, select a provider, then choose an available sign-in method. Paste an API key into the masked field and press Enter, or use browser authorization. |
| Models | Search the models exposed by configured providers. Pick a model in Rune with `/models`. |
| MCP servers | Manage already configured servers. Enable, connect, authenticate, disconnect or disable as available. Add new server definitions in Agent configuration first. |
| Agents | Inspect visible agents and subagents. Internal helpers are hidden. Cabinet is managed separately in configuration. |
| Diagnostics | Inspect the Agent version, deployment and runtime status. |
| Pairing | View or copy the Rune address and stage a new password. For Docker, run `docker restart rune-agent` on the host after saving, then pair again. This interrupts running sessions. |

## Sign in from another computer

SSH does not launch a browser automatically. Click **Open in browser** in a compatible terminal on your laptop, or use `Ctrl+L` to display the URL, `Ctrl+Y` to request a clipboard copy or `Ctrl+G` to toggle a locally generated QR code. For device authorization, enter the displayed code if prompted. The menu waits for approval automatically. Some providers ask for a code to paste back into setup.

For MCP OAuth, approve in the browser. If the browser redirects to an unreachable `localhost` on the laptop, paste the complete callback URL from that browser into the masked field and press Enter. The URL must match the original authorization attempt. Use Esc to stop waiting. Do not share codes, links or callback URLs. Credentials are stored by the running Agent, not by the SSH terminal. Provider and MCP authorization are separate from the Rune pairing password.