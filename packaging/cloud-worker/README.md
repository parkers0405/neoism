# Agent-only Docker image

One image, two startup modes. **Worker is the default** and still requires signed provisioning. For one trusted, self-hosted Rune instance, explicitly select [standalone](#standalone-for-rune). Neither starts a GUI or workspace daemon.

## Build from a Linux artifact

From the repository root, stage just the Linux Agent binary (Bookworm-compatible glibc, matching Docker architecture). For example on Linux with the workspace build prerequisites:

~~~sh
cargo build --locked --release -p neoism-agent --bin neoism-agent
mkdir -p worker-artifacts
cp target/release/neoism-agent worker-artifacts/
docker build -f packaging/cloud-worker/Dockerfile --target agent-worker -t neoism-agent-worker:local .
sh packaging/cloud-worker/smoke.sh
~~~

Alternatively skip Cargo and copy an existing Linux release binary to the same staging path. Set --platform linux/amd64 on build/run for an x86-64 binary on ARM with emulation. AGENT_BINARY overrides the path relative to the repository root (target/ is ignored). Keep credentials and controller files outside the build context. The smoke test uses Docker and OpenSSL, publishes no ports and removes its temporary volumes.

The image includes Node.js 24 and npm for JavaScript and TypeScript plugins, Bash, CA certificates, curl, Git, jq, OpenSSH client, tini and runtime libraries including GBM, Wayland client and xkbcommon. No display server, Neovim, browser, Python, compiler or Bubblewrap is supplied. Add needed tools in a derived image. Runtime availability does not grant plugin permissions. See [DEVELOPMENT.md](DEVELOPMENT.md) for the separate development build.

## Standalone for Rune

### Interactive first run

After building the image, run these on the Docker host with a fresh state volume. The container waits without opening its Agent listener and health checks will not pass until setup completes. If you exit early, repeat the `docker exec` command.

```sh
docker run -d --name rune-agent --read-only --cap-drop ALL --security-opt no-new-privileges \
  --tmpfs /tmp -p 127.0.0.1:4096:4096 -v rune-project:/workspace -v rune-state:/var/lib/neoism \
  -e NEOISM_AGENT_MODE=standalone -e NEOISM_FIRST_RUN=1 neoism-agent-worker:local
docker exec -it rune-agent neoism-agent setup
```

Enter a name and confirm a password. Choose **Local** for the default port, **Private / SSH** for a forwarded laptop port or **Public HTTPS** for an existing endpoint. See [address examples](#choose-the-rune-address). These choices describe how to reach the instance; they do not configure networking. After the Agent starts, copy the URL (`Ctrl+Y`), show a URL-only QR (`Ctrl+G`), connect a provider or finish. The profile and derived credential persist under `/var/lib/neoism/state`. Later starts skip the wizard. Do not combine this mode with a bootstrap password. For a remapped local port, set `NEOISM_INSTANCE_URL` to the address Rune should use.

### Unattended startup

Run the following in **Bash on the Docker host** after building the image. On macOS, run `bash` first if your shell is zsh. Choose the port and optional display URL below before creating the container.

~~~sh
read -rs -p "Instance password: " NEOISM_INSTANCE_PASSWORD; printf "\n"
export NEOISM_INSTANCE_PASSWORD
docker run -d --name rune-agent --read-only --cap-drop ALL --security-opt no-new-privileges \
  --tmpfs /tmp --pids-limit 256 --memory 4g --cpus 2 \
  -p 127.0.0.1:4096:4096 -v rune-project:/workspace -v rune-state:/var/lib/neoism \
  -e NEOISM_AGENT_MODE=standalone -e NEOISM_INSTANCE_PASSWORD neoism-agent-worker:local
unset NEOISM_INSTANCE_PASSWORD
curl -fsS --retry 10 --retry-connrefused --retry-delay 1 http://127.0.0.1:4096/v2/health
~~~

In Rune choose **Pair > Instance**. Enter a name, **http://127.0.0.1:4096** (no /v2) and the instance password. Use a strong, unique password. Replace the old NEOISM_AGENT_TOKEN setting with NEOISM_INSTANCE_PASSWORD and pair again when migrating. Rune remembers a derived bearer credential, which grants access like the password itself. Docker operators can inspect environment variables. Provider credentials are separate. To use an existing checkout replace rune-project with an absolute bind path writable by UID/GID 10001:10001. Both named volumes survive container removal. For a remote machine use an SSH tunnel (ssh -N -L 4096:127.0.0.1:4096 user@host) or a trusted HTTPS proxy; never expose plain HTTP publicly.

Standalone is local Agent authority, including tools and shell, not a multi-tenant sandbox. /workspace is the initial directory, **not a confinement boundary**. Do not share volumes with workers, mount host secrets or the Docker socket, or pass worker configuration. Missing passwords, mixed modes and unknown modes fail startup.

### Choose the Rune address

`localhost` means the computer running Rune. Run the setup command on the Docker host, but enter the address reachable from the Rune client. Use the base URL without `/v2` or `/session`.

| Where Rune runs | Docker host | Address in Pair > Instance | Keep SSH open? |
| --- | --- | --- | --- |
| Same computer | Local Docker | `http://127.0.0.1:4096` | No |
| Laptop with port forwarding | Private VM or home server | `http://127.0.0.1:14096` | Yes |
| Laptop using HTTPS | Azure VM behind a TLS proxy | `https://agent.example.com` | No |

**Local Docker:** Use the startup command above. If another app owns port 4096, replace the mapping with `-p 127.0.0.1:14096:4096`, add `-e NEOISM_INSTANCE_URL=http://127.0.0.1:14096` before the image name and use port 14096 for the health check and Rune. The container still listens on 4096.

**Private VM over SSH:** Keep the default host mapping. On your laptop run the command below, replacing `user@host`. In the resulting remote shell, run `docker exec -it rune-agent neoism-agent setup`. Quit the menu but leave the SSH connection open while using Rune. If you prefer a separate tunnel without a shell, add `-N` to the SSH command. Set `-e NEOISM_INSTANCE_URL=http://127.0.0.1:14096` at container creation if you want Pairing to show this laptop address. Docker cannot detect a port chosen by an SSH client.

```sh
ssh -o ExitOnForwardFailure=yes -L 127.0.0.1:14096:127.0.0.1:4096 user@host
```

**Azure VM with HTTPS:** SSH to the VM, keep the Agent bound to host loopback, and add `-e NEOISM_INSTANCE_URL=https://agent.example.com` before the image name. Replace the example domain with your DNS name. Configure a trusted TLS reverse proxy on the VM to forward requests to `http://127.0.0.1:4096`, preserve Authorization headers and allow streaming responses without buffering. Allow HTTPS through the Azure network security group for intended clients only; do not expose port 4096. Check `curl -fsS https://agent.example.com/v2/health` from the laptop, then pair in Rune. SSH can close once setup is complete. Without HTTPS, use the private tunnel instead.

For Communities, keep each workspace's VM and storage separate. These are manual standalone instructions, not automatic provisioning. The signed worker deployment below uses controller credentials, not the standalone password or setup menu.

### Interactive setup

See the [terminal guide](../../neoism-agent/setup-tui/README.md) for the Mac preview, menus, credentials and browser sign-in.

**Pairing** shows the local address by default. Set `NEOISM_INSTANCE_URL` to the HTTPS address or local tunnel URL used by Rune if it differs. This display setting does not publish a port or configure a proxy. `Ctrl+Y` requests a clipboard copy. **Set new password** stages a derived credential in `/var/lib/neoism/state/instance-token.next`. Restart the container to activate it, then pair again. Keep `NEOISM_INSTANCE_PASSWORD` set for bootstrap; after rotation the persisted `instance-token` takes precedence. Protect the state volume like a password. To revert to the bootstrap password, stop the container and remove both credential files from its state volume before restarting.

Over SSH, select a provider or MCP server and click **Open in browser** in your terminal (Cmd-click or Ctrl-click in some terminals). Device sign-in waits for approval automatically. `Ctrl+G` toggles a locally generated QR code, `Ctrl+Y` requests clipboard copy, `Ctrl+L` shows the full URL, and `Esc` cancels waiting. Terminal support varies. If an MCP login redirects to an unreachable localhost on your laptop, paste that complete callback URL into the masked field and press Enter. Treat sign-in links and callback URLs as secrets.

After the standalone server is healthy, run from a terminal:

~~~sh
docker exec -it rune-agent neoism-agent setup
~~~

No arguments or additional environment settings are needed. Setup uses the same active credential as startup, removes the password before launching Bun and sends the bearer only to `http://127.0.0.1:4096`. Do not pass a token, host or proxy override. Secrets are not command arguments; Docker administrators and processes with access to the environment are trusted. Signed workers and the development worker image do not support setup.

Rebuild **and restage the Linux binary** using the Cargo and copy commands above before rebuilding the image, then recreate the container with its existing volumes. An older binary lacks `setup` and fails the image build. The build installs the locked production dependencies including native OpenTUI for the target Linux architecture, and ships Bun 1.5.0, not Node or a web frontend. Launch never installs packages.

For local development only, run `(cd neoism-agent/setup-tui && bun install --frozen-lockfile)` with Bun 1.5.0 on PATH. With a trusted standalone server already listening on that same loopback address and its `NEOISM_AGENT_TOKEN` exported, run `cargo run -p neoism-agent --bin neoism-agent -- setup`. The local launcher needs the source checkout at its build-time path; a copied binary alone doesn't contain the TUI.

## Signed worker mode

This is a thin **Agent-only container intended to run inside one isolated VM per workspace**. The VM contains the whole standalone Neoism Agent runtime; ordinary file, shell, Git, process, MCP and plugin operations run locally there, subject to Agent permissions and installed capabilities. Tools do not allocate machines. There is no per-tool cloud sandbox or fallback to the application host. The application manages VM lifecycle through the provider-neutral [cloud-runtime library](../../neoism-cloud-runtime/README.md), outside the tool runtime.

This package does not deploy a cloud backend, application gateway, accounts or billing service. It is not a shipped or tested Boat deployment. The workspace daemon is an optional later addition, not part of this image. See [hosted architecture](../../neoism-agent/docs/hosted-control-plane.md).

## Controller provisioning

The controller must authorize the application tenant/workspace, allocate or resume its VM, attach workspace/state storage, then provision a public bootstrap and public verifier as two **read-only files outside `/workspace`** through an authenticated provisioning channel. The runtime identity and generation must agree with the controller's durable machine binding. Bootstrap is loaded at startup, not through `/config`.

| Bootstrap JSON field | Contract |
|---|---|
| `version` | `1` |
| `tenantId`, `workspaceId`, `runtimeId` | Nonblank controller-owned identities |
| `runtimeGeneration` | Positive integer; fence credentials to the current generation |
| `root` | Existing absolute canonical directory; this image requires `/workspace` |
| `expiresAt` | Future Unix seconds computed by the controller for this runtime binding |

The separate verification file contains **exactly 32 raw Ed25519 public-key bytes**, not hex/base64 or a PEM document. The controller creates a fresh private signing seed of exactly 32 bytes per runtime generation and derives the public verifier with `WorkspaceWorkerSigningKey::new(seed)?.verification_key().as_bytes()`. The private seed stays in the application's controller account/secret store: **never send it to the VM, mount it into the container, put it under workspace/state storage, or expose it to SDK clients**. The public verifier is not secret; its read-only, outside-workspace placement protects immutable controller identity, not confidentiality. Network isolation, application authorization and fencing retired VMs remain essential. Provider/model credentials belong in private state or a controlled credential service, never in the workspace tree or image.

For a disposable smoke-test setup, run the following **on the controller**, not inside the worker VM. The supplied [`provision.rs`](provision.rs) example uses the service API to derive the public verifier and writes only public `bootstrap.json` and `verification.key` outputs, with a computed one-hour binding expiry. It is a separate controller example, not a key-generation subcommand of `neoism-agent`. It needs Rust/Cargo, OpenSSL and the service API's Ed25519 implementation; no Python cryptography dependency is assumed. In production use controller-authorized IDs and the current generation from the durable binding, not a constant across replacements.

```sh
# Repository-root path on the controller; private data is outside the build context.
repo=$(pwd)
controller_dir=$(mktemp -d)
chmod 0700 "$controller_dir"
mkdir -m 0700 "$controller_dir/public" "$controller_dir/helper" "$controller_dir/helper/src"
umask 077
openssl rand -out "$controller_dir/signing.seed" 32
cp packaging/cloud-worker/provision.rs "$controller_dir/helper/src/main.rs"
cat > "$controller_dir/helper/Cargo.toml" <<EOF
[package]
name = "worker-provision"
version = "0.1.0"
edition = "2021"
[dependencies]
neoism-agent-service-api = { path = "$repo/neoism-agent/crates/neoism-agent-service-api" }
serde_json = "1"
EOF
cargo run --manifest-path "$controller_dir/helper/Cargo.toml" -- \
  "$controller_dir/signing.seed" "$controller_dir/public" \
  tenant-example workspace-example runtime-example 1
```

This is a documented controller helper invocation, not a build performed by this packaging change. Keep the private seed in the controller's protected secret store for token issuance. Transfer **only** the two public output files to the worker VM's `/srv/neoism-worker/control/` directory using your authenticated provisioning channel. Then, on the worker VM:

```sh
export WORKSPACE_DIR=/srv/neoism-worker/workspace
export STATE_DIR=/srv/neoism-worker/state
export WORKER_BOOTSTRAP_FILE=/srv/neoism-worker/control/bootstrap.json
export WORKER_VERIFICATION_KEY_FILE=/srv/neoism-worker/control/verification.key
sudo install -d -o 10001 -g 10001 -m 0700 "$WORKSPACE_DIR" "$STATE_DIR"
# The provisioning channel must create these public files before this step.
sudo chown 10001:10001 "$WORKER_BOOTSTRAP_FILE" "$WORKER_VERIFICATION_KEY_FILE"
sudo chmod 0400 "$WORKER_BOOTSTRAP_FILE" "$WORKER_VERIFICATION_KEY_FILE"
docker compose -f packaging/cloud-worker/compose.yaml config
docker compose -f packaging/cloud-worker/compose.yaml up -d
curl --fail http://127.0.0.1:4096/v2/health
```

Do not commit generated files. Pre-create bind sources; otherwise Docker may create a directory where a file was expected. Mounts must be readable by uid/gid `10001:10001` and not writable by the runtime. Entrypoint validates required paths, key size, bootstrap identity/expiry and writable directories, then `exec`s the stock CLI under tini. SIGTERM is forwarded; Compose allows 30 seconds before forced termination. No `--web` is used: with no GUI assets, this is API-only.

The equivalent stock CLI invocation is:

```sh
neoism-agent serve --hostname 0.0.0.0 --port 4096 \
  --worker-bootstrap /run/neoism-worker/bootstrap.json \
  --worker-verification-key-file /run/neoism-worker/verification.key
```

The flags require each other. Alternatively supply both `NEOISM_AGENT_WORKER_BOOTSTRAP` and `NEOISM_AGENT_WORKER_VERIFICATION_KEY_FILE` and invoke `neoism-agent serve`. Neither is a bearer token. Do not configure trusted remote bypasses or desktop/operator tokens for this deployment.

## Persistence and connectivity

| Path / variable | Purpose |
|---|---|
| `/workspace` | Writable working tree; bootstrap root and credential directory prefix |
| `/var/lib/neoism` | Durable, private single-workspace state mount; never share across tenants |
| `HOME=/var/lib/neoism/home` | Runtime home |
| `XDG_CONFIG_HOME=/var/lib/neoism/config` | Also `NEOISM_CONFIG_HOME` and `NEOISM_AGENT_CONFIG_DIR`; standalone Agent config sources can use `agent/` below this root |
| `XDG_STATE_HOME=/var/lib/neoism/state` | State base |
| `NEOISM_AGENT_STATE_DIR=/var/lib/neoism/state/neoism-agent` | Explicit Agent session/state directory |
| `NEOISM_AGENT_AUTH_PATH=/var/lib/neoism/state/neoism-agent/auth.json` | explicit provider authentication file; never a controller signing-seed location |
| `XDG_CACHE_HOME=/var/lib/neoism/cache` | Cache |
| `XDG_DATA_HOME=/var/lib/neoism/data` | Data base |
| `/tmp`, `/run` | Bounded ephemeral tmpfs; controller files are nested read-only mounts |

Compose uses a read-only root filesystem, a nonroot user, no capabilities, no privilege escalation, 256 PIDs, 4 GiB memory and two CPUs. It does not mount a Docker socket or host devices. Workspace and state are writable; the root filesystem is read-only by design. These container limits are defense in depth, **not** a replacement for the dedicated VM. Rootless/user-namespace Docker can require different host ownership for bind mounts.

The example publishes only VM loopback port 4096. A separately managed gateway/proxy on the VM can reach that port; for a remote gateway use an authenticated private connection/tunnel, or deliberately bind a private VM interface with firewall restrictions. Public clients connect to the application gateway over TLS, never to an exposed plain HTTP worker port. The gateway authorizes application users, routes only to the current runtime generation and attaches short-lived worker credentials. TLS termination/certificates, VM firewalls, allowed egress destinations and gateway routing are controller responsibilities. The Compose bridge allows egress but does not implement an allowlist.

## Issue credentials in the controller

Use `neoism-agent-service-api` at the runtime's version. This controller API takes the **private 32-byte signing seed**, controller-authorized scopes/quotas and identity; it does not create users or decide entitlements. Only the derived public verifier reaches the VM. Resolve the canonical directory in the **worker filesystem namespace**, not against a controller host directory. The directory must exist within `/workspace`.

```rust,no_run
use neoism_agent_service_api::{
    ActorType, ServiceError, TenantQuotas, WorkspaceWorkerBootstrap,
    WorkspaceWorkerCredentialClaims, WorkspaceWorkerSigningKey,
};
use neoism_agent_service_api::workspace_worker::MAX_WORKSPACE_WORKER_TOKEN_TTL_SECS;
use std::{path::PathBuf, time::{SystemTime, UNIX_EPOCH}};

fn issue_worker_token(
    private_seed: &[u8],
    binding: &WorkspaceWorkerBootstrap,
    subject: String,
    actor_type: ActorType,
    authorized_scopes: Vec<String>,
    authorized_quotas: TenantQuotas,
) -> Result<String, ServiceError> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH)
        .map_err(|_| ServiceError::new("clock before epoch"))?.as_secs() as i64;
    let claims = WorkspaceWorkerCredentialClaims {
        version: 1,
        tenant_id: binding.tenant_id.clone(),
        workspace_id: binding.workspace_id.clone(),
        runtime_id: binding.runtime_id.clone(),
        runtime_generation: binding.runtime_generation,
        subject,
        actor_type,
        directory_prefix: PathBuf::from("/workspace"),
        scopes: authorized_scopes,
        quotas: authorized_quotas,
        issued_at: now,
        expires_at: (now + MAX_WORKSPACE_WORKER_TOKEN_TTL_SECS).min(binding.expires_at),
    };
    WorkspaceWorkerSigningKey::new(private_seed)?.issue(&claims)
}
```

The maximum token lifetime is **300 seconds (five minutes)**. Tokens cannot outlive the bootstrap, and an expired bootstrap cannot issue a valid token. `issue` validates claim shape/TTL; the controller must authorize the actor and scopes and check the binding remains current. The worker independently verifies signature, identity, generation, time and canonical directory admission. Send the returned token in `Authorization: Bearer …`, and rotate credentials/reconnect streams before expiry. No local credential fallback is permitted.

Issue `agent:read` for ordinary read access, `agent:use` for conversation/task execution, or `workspace:admin` for configuration and scoped connector management. Missing or unknown scopes grant no API operations. These permissions do not isolate agents from each other's files on the shared workspace computer. State/secret-path guards are application admission checks, not OS isolation or a guarantee that same-user processes cannot access runtime files. All agents for this workspace share the same computer. The controller signing seed is absent from that computer entirely.

## Readiness and remaining integration

`GET /v2/health` is unauthenticated. The packaged check requires `healthy: true`, `deployment: "workspace-worker"`, `executionAvailable: true` and an unexpired bootstrap. Server health is expiry-aware; the explicit bootstrap expiry check is defense in depth. A healthy HTTP process is not proof that its immutable worker binding is still valid. Changing a mounted file does not refresh the in-memory binding; restart with controller-provisioned binding files. Do not edit files in place under a running instance and treat a health pass as proof of new identity.

Before declaring a deployment ready, the controller must also check the expected identity/generation with an authenticated scoped request, storage availability and required tools/credentials. The server becomes unready and exits when its immutable binding expires, and handles SIGTERM with bounded worker shutdown. SSE streams close when their credentials expire; renew and reconnect rather than assuming an established stream has unlimited validity. Docker marks unhealthy but does not restart unhealthy containers by itself; the controller must drain routing and reconcile/restart explicitly.

The provider-neutral launch and connection flow is implemented in `neoism-cloud-host`: it prepares public launch data, starts the worker through the selected provider, authenticates and verifies worker identity/root/generation, and issues bounded connection grants. `neoism-cloud-runtime` supplies the v2 provider bridge server/client and durable lifecycle registry. A real Docker development provider and end-to-end test exercise repository/worktree creation, multiple sessions, controller restart, stop/resume, persistent state and generation replacement. Docker is explicitly container isolation and does not enforce the requested disk budget; it is not presented as a production VM provider.

A production VM integration supplies a compatible `RuntimeProvider` directly or implements the versioned bridge contract. It must enforce its advertised isolation/resource limits and retain logical workspace/state storage when compute is replaced. No vendor is required by Neoism's core. Provider-specific networking, image distribution, storage backups and infrastructure credentials remain deployment integration responsibilities.

Application/deployment responsibilities: supply the cloud account and model/connector credentials, authorize workspace membership and actor scopes, retain controller signing seeds outside workers, operate the application gateway/TLS and token-issuance policy, and handle subscriptions/VM billing. Providers implementing a custom backend must honor the documented lifecycle and isolation contract.

The standalone worker's public-key bootstrap, authenticated session creation and expiry shutdown are covered by a real child-process integration test. A real development image build/run and brokered Docker end-to-end flow have also passed. This validates the container reference backend, not an unrelated production VM adapter or public application gateway.
