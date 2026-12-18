#!/usr/bin/env bash
set -euo pipefail

# Build and run the Rune workspace without reusing an installed app's daemon.
usage() {
  echo 'Usage: scripts/dev-neoism.sh [--gpuix] [dev|release|build|check|test] [-- app arguments]'
  echo 'Rune is the default; --gpuix selects the legacy launcher.'
}

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
frontend=rune
if [[ "${1:-}" == --gpuix ]]; then frontend=gpuix; shift; fi
profile=dev
case "${1:-}" in
  -h|--help) usage; exit 0 ;;
  ''|--) ;;
  *) profile="$1"; shift ;;
esac

case "$profile" in
  dev|debug) frontend_command=dev ;;
  release|prod) frontend_command=run ;;
  build|build-dev|build-debug) frontend_command=build ;;
  check|test) frontend_command="$profile" ;;
  *) usage >&2; exit 2 ;;
esac
if [[ "${1:-}" == -- ]]; then shift; fi

cd "$repo_root"
dev_dir=dev-neoism
if [[ "$frontend" == rune ]]; then dev_dir=dev-neoism-rune; fi
state_root="${NEOISM_DEV_STATE_ROOT:-${repo_root}/.tmp/${dev_dir}}"
runtime_dir="${NEOISM_DEV_RUNTIME_DIR:-${state_root}/runtime}"
target_dir="${NEOISM_DEV_TARGET_DIR:-${repo_root}/target/${dev_dir}}"
[[ "$target_dir" == /* ]] || target_dir="${repo_root}/${target_dir}"
export CARGO_TARGET_DIR="$target_dir"

if [[ "$frontend" == rune ]]; then
  # Services are in the root Cargo workspace; the app has its own pinned
  # toolchain and build helper. Keep their compiler output separate.
  services=(-p neoism-workspace-daemon -p neoism-agent)
  case "$frontend_command" in
    check|test)
      CARGO_TARGET_DIR="$target_dir/services" cargo "$frontend_command" --locked "${services[@]}"
      if [[ "$frontend_command" == test ]]; then
        exec bash rune/app/build.sh test --locked -- --test-threads=1
      fi
      exec bash rune/app/build.sh check --locked
      ;;
  esac
  build_profile=debug
  build_args=(--locked)
  if [[ "$frontend_command" == run ]]; then
    build_profile=release
    build_args+=(--release)
  fi
  CARGO_TARGET_DIR="$target_dir/services" cargo build "${build_args[@]}" "${services[@]}"
  bash rune/app/build.sh build "${build_args[@]}"
  if [[ "$frontend_command" == build ]]; then exit 0; fi
fi

if [[ "${NEOISM_DEV_FULL_ISOLATION:-0}" == 1 ]]; then
  config_home="${NEOISM_DEV_CONFIG_HOME:-${state_root}/config-home}"
  config_dir="${NEOISM_DEV_CONFIG_DIR:-${config_home}/neoism}"
  data_home="${NEOISM_DEV_DATA_HOME:-${state_root}/data-home}"
  cache_home="${NEOISM_DEV_CACHE_HOME:-${state_root}/cache-home}"
  state_home="${NEOISM_DEV_STATE_HOME:-${state_root}/state-home}"
  mkdir -p "${config_dir}" "${data_home}" "${cache_home}" "${state_home}"
  chmod 700 "${config_dir}"
  export XDG_CONFIG_HOME="${config_home}"
  export XDG_DATA_HOME="${data_home}"
  export XDG_CACHE_HOME="${cache_home}"
  export XDG_STATE_HOME="${state_home}"
  export NEOISM_CONFIG_HOME="${config_dir}"
  export NEOISM_CONFIG_DIR="${config_dir}"
fi

mkdir -p \
  "${runtime_dir}" \
  "${target_dir}"

chmod 700 "${runtime_dir}"

# Keep normal user config/theme/fonts by default. Only isolate the local
# runtime and workspace state so the checkout can run beside the installed app.
export NEOISM_DAEMON_DATA_DIR="${NEOISM_DEV_DAEMON_DATA_DIR:-${state_root}/daemon-data}"
export NEOISM_IPC_SOCKET="${NEOISM_DEV_IPC_SOCKET:-${runtime_dir}/command.sock}"
export NEOISM_STATE_DIR="${NEOISM_DEV_STATE_DIR:-${state_root}/state}"

if [[ "$frontend" == gpuix ]]; then
  export NEOISM_DAEMON_SOCKET="${NEOISM_DEV_DAEMON_SOCKET:-${runtime_dir}/neoism.sock}"
  export NEOISM_DAEMON_ADDR="${NEOISM_DEV_DAEMON_ADDR:-127.0.0.1:0}"
  export NEOISM_GPUIX_STATE_PATH="${NEOISM_DEV_SESSION_PATH:-${state_root}/session.json}"
  exec bash scripts/gpuix.sh "$frontend_command" "$@"
fi

# Rune and the daemon discover the endpoint/token via XDG_RUNTIME_DIR on Unix.
# Preserve access to the real Wayland compositor before redirecting that path.
if [[ -n "${XDG_RUNTIME_DIR:-}" && "${WAYLAND_DISPLAY:-wayland-0}" != /* && -S "${XDG_RUNTIME_DIR}/${WAYLAND_DISPLAY:-wayland-0}" ]]; then
  export WAYLAND_DISPLAY="${XDG_RUNTIME_DIR}/${WAYLAND_DISPLAY:-wayland-0}"
fi
export XDG_RUNTIME_DIR="$runtime_dir"
# Rune discovers a published TCP endpoint, not the legacy Unix socket. Pinning
# either address suppresses --auto-port and leaves it waiting forever for that
# publication. Also discard the installed app's connection/credential overrides
# when this launcher is invoked from one of its terminals.
unset NEOISM_DAEMON_ADDR NEOISM_DAEMON_SOCKET NEOISM_GPUIX_DAEMON_URL
unset NEOISM_AGENT_SERVER NEOISM_SERVER NEOISM_DAEMON_TOKEN NEOISM_AGENT_SIGNING_KEY
export NEOISM_DEV_PRIVATE_AGENT=1
unset NEOISM_RUNE_NO_DAEMON
# Resolve provider sign-ins before redirecting chat history to the dev profile.
if [[ "${NEOISM_DEV_FULL_ISOLATION:-0}" != 1 && -z "${NEOISM_AGENT_AUTH_PATH:-}" ]]; then
  export NEOISM_AGENT_AUTH_PATH="${XDG_STATE_HOME:-$HOME/.local/state}/neoism-agent/auth.json"
fi
if [[ "${NEOISM_DEV_FULL_ISOLATION:-0}" != 1 && -z "${NEOISM_AGENT_MCP_AUTH_PATH:-}" ]]; then
  export NEOISM_AGENT_MCP_AUTH_PATH="${NEOISM_AGENT_STATE_DIR:-${XDG_STATE_HOME:-$HOME/.local/state}/neoism}/mcp-auth.json"
fi
export XDG_STATE_HOME="${NEOISM_DEV_STATE_HOME:-${state_root}/state-home}"
export NEOISM_WORKSPACE_REGISTRY="${NEOISM_WORKSPACE_REGISTRY:-${state_root}/workspaces.json}"
# Rune's existing daemon override uses the legacy prefix even for native launches.
export NEOISM_GPUIX_WORKSPACE_DAEMON="$target_dir/services/$build_profile/neoism-workspace-daemon"
if [[ "${NEOISM_CHAT_FIRST:-}" != 1 ]]; then export NEOISM_WORKSPACE_UI=1; fi
exec "$target_dir/$build_profile/neoism-rune" "$@"
