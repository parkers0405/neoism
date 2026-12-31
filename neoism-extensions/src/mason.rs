use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};

use crate::install_runner::InstallError;
use crate::installed::write_atomic;
use crate::manifest::{ExtensionManifest, GithubAsset, InstallKind, RunSpec};

const MASON_SNAPSHOT_URL: &str =
    "https://github.com/mason-org/mason-registry/releases/latest/download/registry.json.zip";
const CACHE_MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);
/// Bounds on the registry-snapshot download. Without these, a stalled or
/// unreachable network (offline, captive portal, GitHub blocked by a proxy)
/// leaves the background catalog seed awaiting forever — which is why the
/// language-server rows' install buttons could never resolve a real plan and
/// the page appeared to hang on "syncing". reqwest defaults to *no* timeout,
/// so we must set these explicitly.
const FETCH_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const FETCH_TOTAL_TIMEOUT: Duration = Duration::from_secs(60);

pub type MasonRegistry = Vec<MasonPackage>;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MasonPackage {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub categories: Vec<String>,
    #[serde(default)]
    pub languages: Vec<String>,
    #[serde(default)]
    pub homepage: Option<String>,
    pub source: MasonSource,
    #[serde(default)]
    pub bin: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MasonSource {
    pub id: String,
    #[serde(default)]
    pub asset: Option<MasonAssetField>,
    /// Companion packages installed into the same package-manager prefix as
    /// the primary source. Mason uses this for TypeScript/framework plugins
    /// and Ruby LSP add-ons.
    #[serde(default)]
    pub extra_packages: Vec<String>,
}

/// Mason's `asset` is either a single object or an array of per-target objects.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub enum MasonAssetField {
    Single(MasonAsset),
    Multiple(Vec<MasonAsset>),
}

impl MasonAssetField {
    pub fn into_vec(self) -> Vec<MasonAsset> {
        match self {
            MasonAssetField::Single(a) => vec![a],
            MasonAssetField::Multiple(v) => v,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MasonAsset {
    #[serde(default)]
    pub target: MasonTargetField,
    pub file: MasonFileField,
    #[serde(default)]
    pub bin: Option<MasonAssetBinField>,
}

/// A release asset may expose one executable path or a named set of paths.
/// The latter is used by packages such as ElixirLS (`lsp` and `dap`).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub enum MasonAssetBinField {
    Single(String),
    Named(BTreeMap<String, String>),
}

impl MasonAssetBinField {
    fn resolve(&self, selector: Option<&str>) -> Option<&str> {
        match self {
            MasonAssetBinField::Single(path) => Some(path),
            MasonAssetBinField::Named(paths) => {
                selector.and_then(|selector| paths.get(selector).map(String::as_str))
            }
        }
    }
}

/// Mason's `file` is usually a single string (the archive / binary
/// name) but a handful of packages list multiple files per target —
/// e.g. checkmake ships the binary plus its manpage:
/// `["checkmake-...amd64", "checkmake.1:man1/"]`. We accept both
/// shapes and the install runner just uses the first entry as the
/// downloadable artifact.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub enum MasonFileField {
    Single(String),
    Multiple(Vec<String>),
}

impl MasonFileField {
    /// Primary file name — the one the install runner downloads. For
    /// `Multiple`, returns the first entry (the others are extra
    /// payload like manpages).
    pub fn primary(&self) -> &str {
        match self {
            MasonFileField::Single(s) => s.as_str(),
            MasonFileField::Multiple(v) => v.first().map(|s| s.as_str()).unwrap_or(""),
        }
    }
}

/// `target` can be a single string or a vec of strings in Mason.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub enum MasonTargetField {
    Single(String),
    Multiple(Vec<String>),
    None,
}

impl Default for MasonTargetField {
    fn default() -> Self {
        MasonTargetField::None
    }
}

/// Local cache path: `$XDG_CACHE_HOME/neoism/extensions/mason-registry.json`.
pub fn mason_cache_path() -> PathBuf {
    let base = dirs::cache_dir().unwrap_or_else(|| {
        std::env::var("HOME")
            .map(|h| PathBuf::from(h).join(".cache"))
            .unwrap_or_else(|_| PathBuf::from(".cache"))
    });
    base.join("neoism")
        .join("extensions")
        .join("mason-registry.json")
}

/// Download the Mason registry snapshot (zip file). Returns raw bytes.
pub async fn fetch_mason_snapshot() -> Result<Vec<u8>, InstallError> {
    let ua = format!("neoism/{}", env!("CARGO_PKG_VERSION"));
    let client = reqwest::Client::builder()
        .user_agent(ua)
        .connect_timeout(FETCH_CONNECT_TIMEOUT)
        .timeout(FETCH_TOTAL_TIMEOUT)
        .build()
        .map_err(|e| InstallError::Network(e.to_string()))?;
    // Belt-and-suspenders wall-clock cap: `reqwest`'s `.timeout()` covers the
    // request lifecycle, but wrapping the whole send+read guarantees the future
    // resolves even if the client options are ever bypassed. The seed task must
    // ALWAYS complete so the Extensions page stops waiting on the catalog.
    let deadline = FETCH_TOTAL_TIMEOUT + FETCH_CONNECT_TIMEOUT;
    let bytes = tokio::time::timeout(deadline, async {
        let resp = client
            .get(MASON_SNAPSHOT_URL)
            .send()
            .await
            .map_err(|e| InstallError::Network(e.to_string()))?
            .error_for_status()
            .map_err(|e| InstallError::Network(e.to_string()))?;
        resp.bytes()
            .await
            .map_err(|e| InstallError::Network(e.to_string()))
    })
    .await
    .map_err(|_| InstallError::TimedOut {
        tool: "extension catalog download".to_string(),
        seconds: deadline.as_secs(),
    })??;
    Ok(bytes.to_vec())
}

/// Ensure a fresh-enough `registry.json` is cached on disk. Returns the path.
pub async fn ensure_cached_mason_registry() -> Result<PathBuf, InstallError> {
    let path = mason_cache_path();
    if is_fresh(&path) {
        return Ok(path);
    }
    let zip_bytes = fetch_mason_snapshot().await?;
    let json_bytes = extract_registry_json(&zip_bytes)?;
    write_atomic(&path, &json_bytes)?;
    Ok(path)
}

/// Load and parse a Mason registry JSON file from disk.
///
/// **Lenient**: bad individual entries are dropped (logged) rather
/// than killing the whole parse. Mason ships new shape variants
/// faster than we can track them (e.g. `file` was string-only until
/// some entries became arrays), and one schema-novel package
/// shouldn't make all ~1500 packages disappear from the Extensions
/// panel. The outer Vec parses first; each element is then converted
/// individually.
pub fn load_mason_registry(path: &Path) -> Result<MasonRegistry, InstallError> {
    let bytes = std::fs::read(path)?;
    parse_mason_registry(&bytes)
}

/// Parse the Mason registry from raw JSON bytes. See `load_mason_registry`.
pub fn parse_mason_registry(bytes: &[u8]) -> Result<MasonRegistry, InstallError> {
    let raw: Vec<serde_json::Value> = serde_json::from_slice(bytes)
        .map_err(|e| InstallError::ParseManifest(e.to_string()))?;
    let total = raw.len();
    let mut out = Vec::with_capacity(total);
    let mut skipped = 0usize;
    for value in raw {
        let name_hint = value
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("<unknown>")
            .to_string();
        match serde_json::from_value::<MasonPackage>(value) {
            Ok(pkg) => out.push(pkg),
            Err(err) => {
                skipped += 1;
                eprintln!("mason: skipping `{name_hint}`: {err}");
            }
        }
    }
    if skipped > 0 {
        eprintln!(
            "mason: parsed {} of {} packages ({} skipped due to schema mismatch)",
            out.len(),
            total,
            skipped
        );
    }
    Ok(out)
}

fn is_fresh(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    let Ok(modified) = meta.modified() else {
        return false;
    };
    SystemTime::now()
        .duration_since(modified)
        .map(|age| age < CACHE_MAX_AGE)
        .unwrap_or(false)
}

fn extract_registry_json(zip_bytes: &[u8]) -> Result<Vec<u8>, InstallError> {
    let reader = std::io::Cursor::new(zip_bytes);
    let mut archive = zip::ZipArchive::new(reader)
        .map_err(|e| InstallError::ParseManifest(format!("zip open: {e}")))?;
    let mut entry = archive.by_name("registry.json").map_err(|e| {
        InstallError::ParseManifest(format!("registry.json missing: {e}"))
    })?;
    let mut out = Vec::with_capacity(entry.size() as usize);
    entry
        .read_to_end(&mut out)
        .map_err(|e| InstallError::Io(e))?;
    Ok(out)
}

// ---------------------------------------------------------------------------
// purl -> ExtensionManifest translation
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PurlKind {
    Github,
    Npm,
    Pypi,
    Cargo,
    Golang,
    Gem,
}

/// Parse a Mason `pkg:` purl into (kind, name_path, version). `name_path` is
/// scheme-specific: `owner/repo` for github, `pkg_name` (possibly scoped) for
/// npm/pypi/cargo. URL-encoded `%2F` segments inside scoped npm names are
/// decoded so `%40anthropic%2Ffoo` becomes `@anthropic/foo`. Purl qualifiers
/// and subpaths are metadata, not part of the package-manager version.
fn parse_purl(purl: &str) -> Option<(PurlKind, String, String)> {
    let rest = purl.strip_prefix("pkg:")?;
    let (scheme, remainder) = rest.split_once('/')?;
    let (name_path_raw, version_and_metadata) = remainder.rsplit_once('@')?;
    let version = version_and_metadata
        .split_once(['?', '#'])
        .map_or(version_and_metadata, |(version, _)| version);
    if version.is_empty() || name_path_raw.is_empty() {
        return None;
    }
    let mut name_path = decode_purl_component(name_path_raw)?;
    let kind = match scheme {
        "github" => PurlKind::Github,
        "npm" => PurlKind::Npm,
        "pypi" => PurlKind::Pypi,
        "cargo" => PurlKind::Cargo,
        "golang" => PurlKind::Golang,
        "gem" => PurlKind::Gem,
        _ => return None,
    };
    if kind == PurlKind::Golang {
        if let Some((_, subpath)) = version_and_metadata.split_once('#') {
            let subpath = subpath.split_once('?').map_or(subpath, |(path, _)| path);
            let subpath = decode_purl_component(subpath)?;
            if !valid_purl_subpath(&subpath) {
                return None;
            }
            name_path.push('/');
            name_path.push_str(&subpath);
        }
    }
    Some((kind, name_path, version.to_string()))
}

fn valid_purl_subpath(subpath: &str) -> bool {
    !subpath.is_empty()
        && !subpath.starts_with('/')
        && !subpath.ends_with('/')
        && subpath
            .split('/')
            .all(|segment| !segment.is_empty() && segment != "." && segment != "..")
}

fn decode_purl_component(component: &str) -> Option<String> {
    let bytes = component.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] != b'%' {
            decoded.push(bytes[index]);
            index += 1;
            continue;
        }
        let high = *bytes.get(index + 1)?;
        let low = *bytes.get(index + 2)?;
        decoded.push(hex_value(high)? << 4 | hex_value(low)?);
        index += 3;
    }
    String::from_utf8(decoded).ok()
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn mason_asset_to_github_assets(
    asset: &MasonAsset,
    package_bins: &BTreeMap<String, String>,
    fallback_bin: &str,
    bin_selector: Option<&str>,
    version: &str,
) -> Vec<GithubAsset> {
    let default_bin = normalize_direct_executable_path(
        asset
            .bin
            .as_ref()
            .and_then(|bin| bin.resolve(bin_selector))
            .filter(|bin| !bin.is_empty())
            .unwrap_or(fallback_bin),
    );
    let executables = package_bins
        .iter()
        .filter_map(|(name, expression)| {
            resolve_mason_asset_executable(asset, expression, &default_bin)
                .map(|path| (name.clone(), path))
        })
        .collect::<BTreeMap<_, _>>();
    let bin = executables
        .get(fallback_bin)
        .and_then(|recipe| executable_recipe_payload(recipe))
        .unwrap_or_else(|| default_bin.clone());
    // Mason asset names are Liquid templates, not literal release filenames.
    // The registry commonly uses `{{version}}` and
    // `{{ version | strip_prefix "v" }}`.  Sending those braces to GitHub
    // produces a guaranteed 404 (docker-language-server was one visible
    // example).  Mason also permits `archive:destination` in `file`; only the
    // part before the colon is the downloadable asset name.
    let file = render_asset_file(asset.file.primary(), version);
    match &asset.target {
        MasonTargetField::Single(t) => vec![GithubAsset {
            target: t.clone(),
            file: file.clone(),
            bin: bin.clone(),
            executables: executables.clone(),
        }],
        MasonTargetField::Multiple(targets) => targets
            .iter()
            .map(|t| GithubAsset {
                target: t.clone(),
                file: file.clone(),
                bin: bin.clone(),
                executables: executables.clone(),
            })
            .collect(),
        MasonTargetField::None => vec![GithubAsset {
            target: String::new(),
            file,
            bin: bin.clone(),
            executables,
        }],
    }
}

fn resolve_mason_asset_executable(
    asset: &MasonAsset,
    expression: &str,
    primary_path: &str,
) -> Option<String> {
    let compact = expression.split_whitespace().collect::<String>();
    if compact == "{{source.asset.bin}}" {
        return asset
            .bin
            .as_ref()
            .and_then(|bin| bin.resolve(None))
            .map(normalize_direct_executable_path);
    }
    if let Some(selector) = compact
        .strip_prefix("{{source.asset.bin.")
        .and_then(|selector| selector.strip_suffix("}}"))
    {
        return asset
            .bin
            .as_ref()
            .and_then(|bin| bin.resolve(Some(selector)))
            .map(normalize_direct_executable_path);
    }
    if compact == "{{source.asset.file}}" {
        return Some(primary_path.to_string());
    }
    if let Some(path) = compact.strip_prefix("exec:") {
        return (!path.is_empty()).then(|| path.to_string());
    }
    // Preserve only the interpreter recipes the install runner knows how to
    // materialize as fixed argv launchers. This is data, not a shell command.
    if ["dotnet:", "java-jar:", "node:", "ruby:", "php:"]
        .iter()
        .any(|prefix| compact.starts_with(prefix))
        && !compact.contains("{{")
    {
        return Some(compact);
    }
    // Unresolved Liquid/build expressions and unknown recipe schemes are not
    // executable by the generic release runner.
    if compact.contains(':') || compact.contains("{{") || compact.is_empty() {
        return None;
    }
    Some(compact.trim_start_matches("./").to_string())
}

fn executable_recipe_payload(recipe: &str) -> Option<String> {
    for prefix in ["dotnet:", "java-jar:", "node:", "ruby:", "php:"] {
        if let Some(payload) = recipe.strip_prefix(prefix) {
            return (!payload.is_empty()).then(|| payload.to_string());
        }
    }
    (!recipe.is_empty()).then(|| recipe.to_string())
}

fn normalize_direct_executable_path(path: &str) -> String {
    path.strip_prefix("exec:")
        .unwrap_or(path)
        .trim_start_matches("./")
        .to_string()
}

fn render_asset_file(template: &str, version: &str) -> String {
    let artifact = template.split_once(':').map_or(template, |(file, _)| file);
    let mut rendered = artifact.to_string();
    while let Some(start) = rendered.find("{{") {
        let Some(relative_end) = rendered[start + 2..].find("}}") else {
            break;
        };
        let end = start + 2 + relative_end;
        let expression = rendered[start + 2..end].trim();
        let replacement = render_version_expression(expression, version);
        rendered.replace_range(start..end + 2, replacement);
    }
    rendered
}

fn render_version_expression<'a>(expression: &str, version: &'a str) -> &'a str {
    let normalized = expression.replace("||", "|");
    let mut parts = normalized.split('|').map(str::trim);
    if parts.next() != Some("version") {
        return version;
    }
    let Some(filter) = parts.next() else {
        return version;
    };
    let Some(prefix) = filter
        .strip_prefix("strip_prefix")
        .map(str::trim)
        .and_then(|value| value.strip_prefix('"'))
        .and_then(|value| value.strip_suffix('"'))
    else {
        return version;
    };
    version.strip_prefix(prefix).unwrap_or(version)
}

/// Pick the bin name we expose. Prefer a key matching `pkg.name`, otherwise
/// fall back to the first sorted key, otherwise `pkg.name` itself.
fn resolve_bin_name(pkg: &MasonPackage) -> String {
    if pkg.bin.is_empty() {
        return pkg.name.clone();
    }
    if pkg.bin.len() == 1 {
        return pkg
            .bin
            .keys()
            .next()
            .cloned()
            .unwrap_or_else(|| pkg.name.clone());
    }
    if let Some(name) = pkg
        .bin
        .keys()
        .find(|name| name.ends_with("-langserver") || name.contains("language-server"))
    {
        return name.clone();
    }
    if pkg.bin.contains_key(&pkg.name) {
        return pkg.name.clone();
    }
    pkg.bin
        .keys()
        .next()
        .cloned()
        .unwrap_or_else(|| pkg.name.clone())
}

fn asset_bin_selector<'a>(pkg: &'a MasonPackage, bin_name: &str) -> Option<&'a str> {
    let expression = pkg.bin.get(bin_name)?.trim();
    expression
        .strip_prefix("{{source.asset.bin.")
        .and_then(|selector| selector.strip_suffix("}}"))
        .map(str::trim)
        .filter(|selector| !selector.is_empty())
}

/// Translate a single Mason package into our internal ExtensionManifest.
/// Returns Err for unsupported install kinds (purl schemes we don't handle).
pub fn package_to_manifest(
    pkg: &MasonPackage,
) -> Result<ExtensionManifest, InstallError> {
    let (kind, name_path, version) = parse_purl(&pkg.source.id).ok_or_else(|| {
        InstallError::ParseManifest(format!("unsupported purl: {}", pkg.source.id))
    })?;

    let bin_name = resolve_bin_name(pkg);
    let bin_selector = asset_bin_selector(pkg, &bin_name);

    let install = match kind {
        PurlKind::Github => {
            let (owner, repo) = name_path.split_once('/').ok_or_else(|| {
                InstallError::ParseManifest(format!(
                    "github purl missing owner/repo: {}",
                    pkg.source.id
                ))
            })?;
            let asset_field = pkg.source.asset.as_ref().ok_or_else(|| {
                InstallError::ParseManifest(
                    "github source missing asset list".to_string(),
                )
            })?;
            let assets: Vec<GithubAsset> = asset_field
                .clone()
                .into_vec()
                .iter()
                .flat_map(|asset| {
                    mason_asset_to_github_assets(
                        asset,
                        &pkg.bin,
                        &bin_name,
                        bin_selector,
                        &version,
                    )
                })
                .collect();
            if assets.is_empty() {
                return Err(InstallError::ParseManifest(
                    "github source asset list resolved to zero entries".to_string(),
                ));
            }
            InstallKind::GithubRelease {
                owner: owner.to_string(),
                repo: repo.to_string(),
                tag: version.clone(),
                assets,
            }
        }
        PurlKind::Npm => {
            let mut extra_packages = pkg.source.extra_packages.clone();
            // sqlls 1.7.1 imports the protocol package's internal
            // `lib/common/protocol` path. Protocol 3.18's exports hide it,
            // crashing the CLI before it can initialize. Keep this catalog
            // version on the compatible release in its private npm prefix.
            if name_path == "sql-language-server"
                && version == "1.7.1"
                && !extra_packages.iter().any(|package| {
                    package == "vscode-languageserver-protocol"
                        || package.starts_with("vscode-languageserver-protocol@")
                })
            {
                extra_packages.push("vscode-languageserver-protocol@3.17.5".into());
            }
            InstallKind::Npm {
                package: name_path,
                version: version.clone(),
                extra_packages,
            }
        }
        PurlKind::Pypi => InstallKind::Pip {
            package: name_path,
            version: version.clone(),
        },
        PurlKind::Cargo => InstallKind::Cargo {
            crate_name: name_path,
            version: version.clone(),
            features: Vec::new(),
        },
        PurlKind::Golang => InstallKind::Go {
            package: name_path,
            version: version.clone(),
        },
        PurlKind::Gem => InstallKind::Gem {
            package: name_path,
            version: version.clone(),
            extra_packages: pkg.source.extra_packages.clone(),
        },
    };

    let run = Some(RunSpec {
        command: vec![bin_name],
        env: BTreeMap::new(),
    });

    Ok(ExtensionManifest {
        id: pkg.name.clone(),
        name: pkg.name.clone(),
        version,
        description: pkg.description.trim().to_string(),
        author: String::new(),
        downloads: None,
        categories: pkg.categories.clone(),
        languages: pkg.languages.clone(),
        repository_url: None,
        homepage: pkg.homepage.clone(),
        executables: pkg.bin.keys().cloned().collect(),
        install,
        run,
        env_keys: Vec::new(),
    })
}

/// Convenience: translate the whole registry, dropping packages whose source
/// purl we don't support yet. Skipped packages are logged so the registry
/// generator step can audit coverage.
pub fn translate_registry(registry: &MasonRegistry) -> Vec<ExtensionManifest> {
    let mut out = Vec::with_capacity(registry.len());
    for pkg in registry {
        match package_to_manifest(pkg) {
            Ok(m) => out.push(m),
            Err(e) => {
                eprintln!("mason: skipping `{}` ({}): {}", pkg.name, pkg.source.id, e)
            }
        }
    }
    out
}
