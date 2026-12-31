pub mod agent_config;
pub mod install_runner;
pub mod installed;
pub mod managed_bin;
pub mod manifest;
pub mod mason;
pub mod paths;
pub mod trust;
#[cfg(windows)]
pub(crate) mod windows_process;

pub use agent_config::{
    agent_config_path, disable_builtin_mcp_entry, install_mcp_entry, uninstall_mcp_entry,
};
pub use install_runner::{
    install, reconcile_managed_installs, record_installed, supported_on_current_host,
    InstallError, InstallHandle, ProgressEvent, ReconcileReport,
};
pub use installed::{InstalledEntry, InstalledIndex};
pub use managed_bin::{
    managed_bin_map, managed_bin_map_from, managed_bin_map_json,
    managed_bin_map_json_from,
};
pub use manifest::*;
pub use mason::{
    ensure_cached_mason_registry, load_mason_registry, package_to_manifest,
    translate_registry, MasonPackage, MasonRegistry,
};

/// JSON text of the build-time generated MCP registry. The contents are
/// produced by `build.rs` from `data/mcp_curated.json` and are committed
/// to git so consumers do not need network at compile time.
pub fn bundled_mcp_registry() -> &'static str {
    include_str!("../data/mcp_registry.json")
}

/// Parse the bundled MCP registry into a `Vec<ExtensionManifest>`.
pub fn parse_bundled_mcp_registry() -> Result<Vec<ExtensionManifest>, InstallError> {
    serde_json::from_str(bundled_mcp_registry())
        .map_err(|e| InstallError::ParseManifest(e.to_string()))
}
