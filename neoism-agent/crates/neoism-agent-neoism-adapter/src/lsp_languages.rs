#[path = "lsp_languages/registry.rs"]
mod registry;
#[path = "lsp_languages/types.rs"]
mod types;
pub(super) use registry::LANGUAGE_SPECS;
use types::{CatalogPackageSpec, LanguageRoute};
pub(super) use types::{LanguageSpec, LspTransportSpec, WorkspaceRootStrategySpec};
