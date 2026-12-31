use super::*;

fn asset(target: &str, file: &str, bin: &str) -> GithubAsset {
    GithubAsset {
        target: target.to_string(),
        file: file.to_string(),
        bin: bin.to_string(),
        executables: std::collections::BTreeMap::new(),
    }
}

#[tokio::test]
async fn npm_multi_binary_manifest_resolves_every_private_shim() {
    let install_dir = reconciliation_dir("npm-multi-bin");
    let bin_dir = install_dir.join("node_modules").join(".bin");
    let cli = npm_bin_path(&bin_dir, "pyright");
    let server = npm_bin_path(&bin_dir, "pyright-langserver");
    write_test_executable(&cli);
    write_test_executable(&server);
    let manifest = npm_reconciliation_manifest("pyright", "pyright-langserver");
    let mut manifest = manifest;
    manifest.executables = vec!["pyright".into(), "pyright-langserver".into()];
    let names = declared_executable_names(&manifest).unwrap();
    let resolved = resolve_installed_binaries(&manifest, &install_dir, &server, &names)
        .await
        .unwrap();
    assert_eq!(
        resolved,
        vec![
            ("pyright-langserver".to_string(), server),
            ("pyright".to_string(), cli),
        ]
    );
    let _ = std::fs::remove_dir_all(install_dir);
}

#[test]
fn package_manager_arguments_reject_option_and_whitespace_injection() {
    assert!(npm_package_specs("--ignore-scripts", "1", &[]).is_err());
    assert!(npm_package_specs("safe", "1", &["bad package".to_string()]).is_err());
    assert!(split_gem_package_spec("--install-dir").is_err());
    assert!(split_gem_package_spec("ruby-lsp@0.26.10").is_ok());
}

#[tokio::test]
async fn gem_shim_restores_private_gem_environment() {
    let dir = reconciliation_dir("gem-shim");
    let gem_home = dir.join("gem-home");
    let wrapper = dir.join("gem-wrappers").join("solargraph");
    write_test_executable(&wrapper);
    let shim = gem_shim_path(&dir, "solargraph");
    write_gem_shim(&shim, &gem_home, &wrapper).await.unwrap();
    let contents = std::fs::read_to_string(&shim).unwrap();
    assert!(contents.contains("GEM_HOME="));
    assert!(contents.contains("GEM_PATH="));
    assert!(contents.contains("solargraph"));
    assert!(valid_executable_file(&shim));
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn release_interpreter_recipe_becomes_a_fixed_argv_launcher() {
    let dir = reconciliation_dir("dotnet-launcher");
    let payload = dir.join("libexec").join("Server.dll");
    std::fs::create_dir_all(payload.parent().unwrap()).unwrap();
    std::fs::write(&payload, b"managed assembly").unwrap();

    let launcher =
        materialize_github_executable(&dir, "server", "dotnet:libexec/Server.dll")
            .await
            .unwrap();
    assert!(valid_executable_file(&launcher));
    let contents = std::fs::read_to_string(&launcher).unwrap();
    assert!(contents.contains("dotnet"));
    assert!(contents.contains("Server.dll"));
    assert!(!contents.contains("sh -c"));
    assert!(
        materialize_github_executable(&dir, "escape", "dotnet:../outside.dll")
            .await
            .is_err()
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn tar_xz_release_is_extracted_instead_of_linked_as_an_archive() {
    let dir = reconciliation_dir("tar-xz");
    let staged = dir.join("zls.tar.xz");
    {
        let file = std::fs::File::create(&staged).unwrap();
        let encoder = xz2::write::XzEncoder::new(file, 1);
        let mut archive = tar::Builder::new(encoder);
        let payload = b"#!/bin/sh\nexit 0\n";
        let mut header = tar::Header::new_gnu();
        header.set_size(payload.len() as u64);
        header.set_mode(0o755);
        header.set_cksum();
        archive
            .append_data(&mut header, "zls", &payload[..])
            .unwrap();
        let encoder = archive.into_inner().unwrap();
        encoder.finish().unwrap();
    }
    let target = dir.join("expected").join("zls");
    extract_asset(&staged, &dir, &target, "zls-x86_64-linux.tar.xz")
        .await
        .unwrap();
    assert_eq!(
        std::fs::read(dir.join("zls")).unwrap(),
        b"#!/bin/sh\nexit 0\n"
    );
    assert!(
        !target.exists(),
        "an archive must not be renamed as the binary"
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn background_record_commit_preserves_existing_entries() {
    let dir = std::env::temp_dir().join(format!(
        "neoism-install-record-{}-{}",
        std::process::id(),
        now_ms()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("installed.json");
    let entry = |id: &str| InstalledEntry {
        id: id.to_string(),
        version: "1.0.0".to_string(),
        install_kind: "test".to_string(),
        bin_path: Some(dir.join(id)),
        installed_at: 1,
    };

    persist_installed_entry_to(&path, entry("first")).unwrap();
    persist_installed_entry_to(&path, entry("rust-analyzer")).unwrap();

    let index = InstalledIndex::load_from(&path).unwrap();
    assert!(index.is_installed("first"));
    assert!(index.is_installed("rust-analyzer"));
    let _ = std::fs::remove_dir_all(dir);
}

fn reconciliation_manifest(id: &str, command: &str) -> ExtensionManifest {
    ExtensionManifest {
        id: id.to_string(),
        name: id.to_string(),
        version: "2026-07-13".to_string(),
        description: String::new(),
        author: String::new(),
        downloads: None,
        categories: vec!["LSP".to_string()],
        languages: vec!["Test".to_string()],
        repository_url: None,
        homepage: None,
        executables: vec![command.to_string()],
        install: InstallKind::GithubRelease {
            owner: "owner".to_string(),
            repo: id.to_string(),
            tag: "2026-07-13".to_string(),
            assets: vec![asset(current_target(), "server.gz", command)],
        },
        run: Some(crate::manifest::RunSpec {
            command: vec![command.to_string()],
            env: std::collections::BTreeMap::new(),
        }),
        env_keys: Vec::new(),
    }
}

fn npm_reconciliation_manifest(id: &str, command: &str) -> ExtensionManifest {
    let mut manifest = reconciliation_manifest(id, command);
    manifest.version = "5.6.0".to_string();
    manifest.install = InstallKind::Npm {
        package: id.to_string(),
        version: manifest.version.clone(),
        extra_packages: Vec::new(),
    };
    manifest
}

fn go_reconciliation_manifest(id: &str, command: &str) -> ExtensionManifest {
    let mut manifest = reconciliation_manifest(id, command);
    manifest.version = "v0.23.0".to_string();
    manifest.install = InstallKind::Go {
        package: "golang.org/x/tools/gopls".to_string(),
        version: manifest.version.clone(),
    };
    manifest
}

fn gem_reconciliation_manifest(id: &str, command: &str) -> ExtensionManifest {
    let mut manifest = reconciliation_manifest(id, command);
    manifest.version = "0.60.2".to_string();
    manifest.install = InstallKind::Gem {
        package: id.to_string(),
        version: manifest.version.clone(),
        extra_packages: Vec::new(),
    };
    manifest
}

fn reconciliation_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "neoism-reconcile-{label}-{}-{}",
        std::process::id(),
        now_ms()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn write_test_executable(path: &Path) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, b"managed executable").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

fn link_test_managed_bin(target: &Path, link: &Path) {
    if let Some(parent) = link.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
    #[cfg(windows)]
    std::fs::copy(target, link).unwrap();
}

#[test]
fn reconciliation_recovers_only_a_valid_managed_install() {
    let extensions_dir = reconciliation_dir("valid");
    let index_path = extensions_dir.join("installed.json");
    let mut manifest = reconciliation_manifest("rust-analyzer", "rust-analyzer");
    let platform_bin = "rust-analyzer-x86_64-unknown-linux-gnu";
    let InstallKind::GithubRelease { assets, .. } = &mut manifest.install else {
        unreachable!()
    };
    assets[0].bin = platform_bin.to_string();
    let target = extensions_dir
        .join("installed")
        .join("rust-analyzer")
        .join(platform_bin);
    let managed_bin = extensions_dir.join("bin").join("rust-analyzer");
    write_test_executable(&target);
    link_test_managed_bin(&target, &managed_bin);

    let report = reconcile_managed_installs_from(
        std::slice::from_ref(&manifest),
        &extensions_dir,
        &index_path,
    )
    .unwrap();

    assert_eq!(report.recovered, vec!["rust-analyzer"]);
    let entry = report.index.get("rust-analyzer").unwrap();
    assert_eq!(entry.version, manifest.version);
    assert_eq!(entry.bin_path.as_deref(), Some(managed_bin.as_path()));
    let persisted = InstalledIndex::load_from(&index_path).unwrap();
    assert!(persisted.is_installed("rust-analyzer"));
    let _ = std::fs::remove_dir_all(extensions_dir);
}

#[test]
fn reconciliation_recovers_an_npm_managed_shim() {
    let extensions_dir = reconciliation_dir("npm");
    let index_path = extensions_dir.join("installed.json");
    let manifest =
        npm_reconciliation_manifest("bash-language-server", "bash-language-server");
    let shim = extensions_dir
        .join("installed")
        .join("bash-language-server")
        .join("node_modules")
        .join(".bin")
        .join("bash-language-server");
    let managed_bin = extensions_dir.join("bin").join("bash-language-server");
    write_test_executable(&shim);
    link_test_managed_bin(&shim, &managed_bin);

    let report =
        reconcile_managed_installs_from(&[manifest], &extensions_dir, &index_path)
            .unwrap();

    assert_eq!(report.recovered, vec!["bash-language-server"]);
    assert_eq!(
        report
            .index
            .get("bash-language-server")
            .and_then(|entry| entry.bin_path.as_deref()),
        Some(managed_bin.as_path())
    );
    let _ = std::fs::remove_dir_all(extensions_dir);
}

#[test]
fn reconciliation_recovers_a_private_go_binary() {
    let extensions_dir = reconciliation_dir("go");
    let index_path = extensions_dir.join("installed.json");
    let manifest = go_reconciliation_manifest("gopls", "gopls");
    let private_bin =
        go_bin_path(&extensions_dir.join("installed").join("gopls"), "gopls");
    let managed_bin = extensions_dir.join("bin").join("gopls");
    write_test_executable(&private_bin);
    link_test_managed_bin(&private_bin, &managed_bin);

    let report = reconcile_managed_installs_from(
        std::slice::from_ref(&manifest),
        &extensions_dir,
        &index_path,
    )
    .unwrap();

    assert_eq!(report.recovered, vec!["gopls"]);
    assert_eq!(report.index.get("gopls").unwrap().install_kind, "go");
    let _ = std::fs::remove_dir_all(extensions_dir);
}

#[test]
fn reconciliation_recovers_a_private_gem_shim() {
    let extensions_dir = reconciliation_dir("gem");
    let index_path = extensions_dir.join("installed.json");
    let manifest = gem_reconciliation_manifest("solargraph", "solargraph");
    let shim = gem_shim_path(
        &extensions_dir.join("installed").join("solargraph"),
        "solargraph",
    );
    let managed_bin = extensions_dir.join("bin").join("solargraph");
    write_test_executable(&shim);
    link_test_managed_bin(&shim, &managed_bin);

    let report = reconcile_managed_installs_from(
        std::slice::from_ref(&manifest),
        &extensions_dir,
        &index_path,
    )
    .unwrap();

    assert_eq!(report.recovered, vec!["solargraph"]);
    assert_eq!(report.index.get("solargraph").unwrap().install_kind, "gem");
    let _ = std::fs::remove_dir_all(extensions_dir);
}

#[test]
fn reconciliation_never_claims_an_arbitrary_path_binary() {
    let root = reconciliation_dir("path-only");
    let extensions_dir = root.join("extensions");
    let index_path = extensions_dir.join("installed.json");
    let external = root.join("path-bin").join("rust-analyzer");
    write_test_executable(&external);
    let manifest = reconciliation_manifest("rust-analyzer", "rust-analyzer");

    let report =
        reconcile_managed_installs_from(&[manifest], &extensions_dir, &index_path)
            .unwrap();

    assert!(report.recovered.is_empty());
    assert!(!report.index.is_installed("rust-analyzer"));
    assert!(!index_path.exists());
    let _ = std::fs::remove_dir_all(root);
}

#[cfg(unix)]
#[test]
fn reconciliation_rejects_a_managed_link_that_escapes_its_install_dir() {
    let root = reconciliation_dir("escape");
    let extensions_dir = root.join("extensions");
    let index_path = extensions_dir.join("installed.json");
    let install_dir = extensions_dir.join("installed").join("rust-analyzer");
    std::fs::create_dir_all(&install_dir).unwrap();
    let expected = install_dir.join("rust-analyzer");
    let external = root.join("outside").join("rust-analyzer");
    let managed_bin = extensions_dir.join("bin").join("rust-analyzer");
    write_test_executable(&expected);
    write_test_executable(&external);
    link_test_managed_bin(&external, &managed_bin);
    let manifest = reconciliation_manifest("rust-analyzer", "rust-analyzer");

    let report =
        reconcile_managed_installs_from(&[manifest], &extensions_dir, &index_path)
            .unwrap();

    assert!(report.recovered.is_empty());
    assert!(!report.index.is_installed("rust-analyzer"));
    let _ = std::fs::remove_dir_all(root);
}