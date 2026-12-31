use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use neoism_agent_service_api::{
    AgentServices, ConfigSourceService, DocumentationService, ExecutableError,
    ExecutableRequest, ExecutableResult, ExecutableService, ExecutableSource,
    MemoryService, StandardExecutableService,
};

mod config;
mod docs;
mod lsp;
mod memory;

#[cfg(test)]
fn test_env_lock() -> &'static std::sync::Mutex<()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    &LOCK
}

pub fn neoism_services() -> AgentServices {
    let documentation = Arc::new(docs::NeoismDocumentationService);
    let memory = Arc::new(memory::NeoismMemoryService::new());
    AgentServices::new(
        Arc::new(NeoismExecutableService::new()),
        Arc::new(neoism_agent_workspace_search_fff::FffWorkspaceSearchService::new()),
    )
    .with_language_capabilities(Arc::new(lsp::NeoismLanguageCapabilityService::new()))
    .with_config(Arc::new(config::NeoismConfigSourceService::new())
        as Arc<dyn ConfigSourceService>)
    .with_documentation(documentation.clone() as Arc<dyn DocumentationService>)
    .with_memory(memory.clone() as Arc<dyn MemoryService>)
}

pub fn language_capability_snapshot(
) -> Arc<neoism_agent_service_api::LanguageCapabilitySnapshot> {
    use neoism_agent_service_api::LanguageCapabilityService as _;
    lsp::NeoismLanguageCapabilityService::new().snapshot()
}

pub struct NeoismExecutableService {
    managed: BTreeMap<String, String>,
    standard: StandardExecutableService,
}

impl NeoismExecutableService {
    pub fn new() -> Self {
        // TODO: neoism-extensions currently reconciles legacy installs while
        // building this map. Keep that product side effect isolated here until
        // it exposes a side-effect-free installed-binary snapshot API.
        let managed =
            neoism_extensions::managed_bin::managed_bin_map().unwrap_or_default();
        Self {
            managed,
            standard: StandardExecutableService,
        }
    }
}

impl Default for NeoismExecutableService {
    fn default() -> Self {
        Self::new()
    }
}

impl ExecutableService for NeoismExecutableService {
    fn resolve(
        &self,
        request: &ExecutableRequest,
    ) -> Result<ExecutableResult, ExecutableError> {
        use neoism_agent_service_api::ExecutablePurpose;

        let program = Path::new(&request.program);
        if program.is_absolute() || program.components().count() > 1 {
            return self.standard.resolve(request);
        }
        let program_key = program.file_name().and_then(|name| name.to_str());
        let managed = if request.purpose == ExecutablePurpose::LanguageServer {
            // Package IDs can name unrelated tools (e.g. "python" is a notebook
            // kernel). An LSP must resolve to the executable it requested.
            program_key
                .and_then(|name| self.managed.get(name))
                .or_else(|| {
                    request
                        .preferred_ids
                        .iter()
                        .filter_map(|id| self.managed.get(id))
                        .find(|path| {
                            Path::new(path).file_name().and_then(|name| name.to_str())
                                == program_key
                        })
                })
        } else {
            request
                .preferred_ids
                .iter()
                .filter_map(|id| self.managed.get(id))
                .chain(
                    program_key
                        .into_iter()
                        .filter_map(|name| self.managed.get(name)),
                )
                .next()
        };
        if let Some(path) = managed {
            let managed_request = ExecutableRequest::new(path, request.purpose.clone());
            if let Ok(mut result) = self.standard.resolve(&managed_request) {
                result.source = ExecutableSource::Managed {
                    provider: "neoism-extensions".to_string(),
                };
                return Ok(result);
            }
        }
        self.standard.resolve(request)
    }
}
