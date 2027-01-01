//! Shared, metadata-only Neoism package manifest.
//!
//! Parsing this DTO never loads Lua, starts a process, or resolves an editor
//! entrypoint. Hosts independently authorize each target before execution.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{HostCapability, PluginScope};

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct NeoismPackageManifest {
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(alias = "api_version")]
    pub api_version: u32,
    /// Backward-compatible editor-only entrypoint.
    pub entrypoint: Option<String>,
    pub editor: Option<PackageEditorEntrypoint>,
    pub agent: Option<PackageAgentEntrypoint>,
    pub platforms: Vec<String>,
    pub dependencies: Vec<String>,
    /// Editor fields remain portable without making Agent depend on editor DTOs.
    pub triggers: Vec<Value>,
    pub capabilities: Vec<Value>,
    pub metadata: BTreeMap<String, Value>,
}

impl Default for NeoismPackageManifest {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            version: String::new(),
            api_version: 1,
            entrypoint: None,
            editor: None,
            agent: None,
            platforms: Vec::new(),
            dependencies: Vec::new(),
            triggers: Vec::new(),
            capabilities: Vec::new(),
            metadata: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, rename_all = "camelCase")]
pub struct PackageEditorEntrypoint {
    pub entrypoint: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, rename_all = "camelCase")]
pub struct PackageAgentEntrypoint {
    pub runtime: AgentEntrypointRuntime,
    pub entrypoint: String,
    pub command: Vec<String>,
    pub capabilities: Vec<HostCapability>,
    pub scope: PluginScope,
    pub event_namespaces: Vec<String>,
}

impl Default for PackageAgentEntrypoint {
    fn default() -> Self {
        Self {
            runtime: AgentEntrypointRuntime::Process,
            entrypoint: String::new(),
            command: Vec::new(),
            capabilities: Vec::new(),
            scope: PluginScope::Workspace,
            event_namespaces: Vec::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum AgentEntrypointRuntime {
    #[default]
    Process,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum PackageLocation {
    User,
    Workspace,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum PackageLifecycleState {
    Discovered,
    Incompatible,
    PermissionRequired,
    Trusted,
    Enabled,
    Loading,
    Active,
    Degraded,
    Failed,
    Disabled,
    UpdateAvailable,
    Restoring,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PackageDiagnostic {
    pub code: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PackageLifecycleInfo {
    pub package_id: String,
    pub state: PackageLifecycleState,
    pub source: PackageLocation,
    pub revision: String,
    pub scope: PluginScope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_id: Option<String>,
    #[serde(default)]
    pub requested_capabilities: Vec<HostCapability>,
    #[serde(default)]
    pub granted_capabilities: Vec<HostCapability>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retained_revision: Option<String>,
    #[serde(default)]
    pub lease_active: bool,
    #[serde(default)]
    pub diagnostics: Vec<PackageDiagnostic>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PackageTrustRecord {
    pub workspace_id: String,
    pub package_id: String,
    pub revision: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<PluginScope>,
    /// Exact user/session pin. Workspace scope continues to use workspaceId.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_id: Option<String>,
    #[serde(default)]
    pub capabilities: Vec<HostCapability>,
    #[serde(default)]
    pub executable_approved: bool,
    #[serde(default)]
    pub native_approved: bool,
}
