//! Bridge from `InstalledIndex` to Neoism's managed tool resolution.
//!
//! Language-server and formatter adapters begin with a portable command name
//! (for example `rust-analyzer` or `black`). When a user installs a tool
//! through Extensions, Neoism drops a launcher under `paths::bin_dir()` and
//! records it in `installed.json`. This module resolves those records before
//! falling back to `$PATH`.
//!
//! Keying by both package id and executable filename lets a runtime adapter
//! resolve packages whose registry id differs from its command. Entries
//! without a `bin_path` (server-side packages, scripts
//! installed without a managed binary) are skipped — they have nothing
//! to offer the resolver.
//!
//! Cross-name fallback matters for packages such as `json-lsp`, whose runtime
//! command is `vscode-json-language-server`; the filename key makes that
//! relationship data-driven instead of an adapter-specific alias.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::install_runner::InstallError;
use crate::installed::InstalledIndex;
use crate::manifest::ExtensionManifest;
use crate::paths;

static STARTUP_MANIFESTS: OnceLock<Vec<ExtensionManifest>> = OnceLock::new();

/// Build a `{ extension_id → absolute_bin_path }` map from the live
/// `installed.json` index. Entries without a `bin_path` are dropped
/// — they cannot satisfy a `cmd[1]` lookup. Empty result is valid
/// (fresh install, nothing managed yet).
pub fn managed_bin_map() -> Result<BTreeMap<String, String>, InstallError> {
    // Command resolution runs during LSP startup, before the Extensions page
    // necessarily opens. Reconcile old, fully-installed Mason packages here
    // so an orphaned managed binary becomes immediately usable. This never
    // consults PATH; the reconciler only accepts binaries rooted in Neoism's
    // own managed store.
    let manifests = STARTUP_MANIFESTS.get_or_init(|| {
        let Ok(registry) =
            crate::mason::load_mason_registry(&crate::mason::mason_cache_path())
        else {
            return Vec::new();
        };
        let manifests = crate::mason::translate_registry(&registry);
        if let Err(error) = crate::install_runner::reconcile_managed_installs(&manifests)
        {
            eprintln!("neoism: managed extension reconciliation failed: {error}");
        }
        manifests
    });
    let mut managed =
        managed_bin_map_from_manifests(&paths::installed_record_path(), manifests)?;
    managed.extend(managed_node_bins());
    Ok(managed)
}

fn managed_node_bins() -> BTreeMap<String, String> {
    let root = paths::node_dir().join(format!(
        "v{}",
        crate::install_runner::managed_node::NODE_VERSION
    ));
    #[cfg(windows)]
    let candidates = [
        ("node", root.join("node.exe")),
        ("npm", root.join("npm.cmd")),
        ("npx", root.join("npx.cmd")),
    ];
    #[cfg(not(windows))]
    let candidates = [
        ("node", root.join("bin/node")),
        ("npm", root.join("bin/npm")),
        ("npx", root.join("bin/npx")),
    ];
    candidates
        .into_iter()
        .filter(|(_, path)| path.is_file())
        .map(|(name, path)| (name.to_string(), path.to_string_lossy().into_owned()))
        .collect()
}

/// Path-explicit variant for tests. Keeps the production path
/// untouched while letting tests point at a temp `installed.json`.
pub fn managed_bin_map_from(
    path: &Path,
) -> Result<BTreeMap<String, String>, InstallError> {
    managed_bin_map_from_manifests(path, &[])
}

/// Build the managed command map with catalog metadata. The manifest's
/// executable list resolves every package-provided command and also repairs
/// legacy records whose primary path pointed at a sibling CLI rather than the
/// language-server executable. No package id is special-cased.
pub fn managed_bin_map_from_manifests(
    path: &Path,
    manifests: &[ExtensionManifest],
) -> Result<BTreeMap<String, String>, InstallError> {
    let index = InstalledIndex::load_from(path)?;
    let manifest_by_id: BTreeMap<&str, &ExtensionManifest> = manifests
        .iter()
        .map(|manifest| (manifest.id.as_str(), manifest))
        .collect();
    let mut resolved = Vec::new();
    for (id, entry) in &index.entries {
        let Some(recorded_bin) = entry.bin_path.as_ref() else {
            continue;
        };
        let manifest = manifest_by_id.get(id.as_str()).copied();
        let primary = manifest
            .and_then(|manifest| manifest.run.as_ref())
            .and_then(|run| run.command.first())
            .and_then(|command| sibling_bin(recorded_bin, command))
            .unwrap_or_else(|| recorded_bin.clone());
        resolved.push((id.as_str(), primary, manifest));
    }

    // Canonical package ids always win over aliases, independent of BTreeMap
    // ordering or a package whose executable happens to equal another id.
    let mut out = BTreeMap::new();
    for (id, primary, _) in &resolved {
        out.insert((*id).to_string(), primary.display().to_string());
    }
    for (_, primary, manifest) in resolved {
        let primary_string = primary.display().to_string();
        if let Some(file_name) = primary.file_name().and_then(|name| name.to_str()) {
            out.entry(file_name.to_string())
                .or_insert_with(|| primary_string.clone());
        }
        if let Some(manifest) = manifest {
            let mut names = manifest.executables.clone();
            if let Some(command) =
                manifest.run.as_ref().and_then(|run| run.command.first())
            {
                if !names.contains(command) {
                    names.push(command.clone());
                }
            }
            for name in names {
                if let Some(bin) = sibling_bin(&primary, &name) {
                    out.entry(name).or_insert_with(|| bin.display().to_string());
                }
            }
        }
    }
    Ok(out)
}

fn sibling_bin(bin: &Path, name: &str) -> Option<PathBuf> {
    if executable_name_matches(bin, name) && bin.exists() {
        return Some(bin.to_path_buf());
    }
    if let Some(candidate) = sibling_from_parent(bin, name) {
        return Some(candidate);
    }
    if let Ok(target) = std::fs::read_link(bin) {
        let resolved_target = if target.is_absolute() {
            target
        } else {
            bin.parent()?.join(target)
        };
        if let Some(candidate) = sibling_from_parent(&resolved_target, name) {
            return Some(candidate);
        }
    }
    let canonical = std::fs::canonicalize(bin).ok()?;
    sibling_from_parent(&canonical, name)
}

fn executable_name_matches(path: &Path, name: &str) -> bool {
    let Some(file_name) = path.file_name().and_then(|value| value.to_str()) else {
        return false;
    };
    file_name == name
        || file_name.strip_suffix(".exe") == Some(name)
        || file_name.strip_suffix(".cmd") == Some(name)
        || file_name.strip_suffix(".bat") == Some(name)
}

fn sibling_from_parent(bin: &Path, name: &str) -> Option<PathBuf> {
    let parent = bin.parent()?;
    std::iter::once(name.to_string())
        .chain(["exe", "cmd", "bat"].map(|suffix| format!("{name}.{suffix}")))
        .map(|name| parent.join(name))
        .find(|candidate| candidate.is_file())
}

/// JSON-encode `managed_bin_map()` for compatibility consumers. On any error
/// (missing index, bad JSON, IO), return `"{}"`; command resolution can still
/// fall back to `$PATH`.
pub fn managed_bin_map_json() -> String {
    managed_bin_map()
        .ok()
        .and_then(|m| serde_json::to_string(&m).ok())
        .unwrap_or_else(|| "{}".to_string())
}

/// Path-explicit JSON variant for tests.
pub fn managed_bin_map_json_from(path: &Path) -> String {
    managed_bin_map_from(path)
        .ok()
        .and_then(|m| serde_json::to_string(&m).ok())
        .unwrap_or_else(|| "{}".to_string())
}
