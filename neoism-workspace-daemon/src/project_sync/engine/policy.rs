//! A path excluded here cannot be offered, requested, deleted or introduced by a commit.
pub(super) fn path(path: &str) -> bool {
    if path.len() > 1024 || path.contains(['\\', ':']) || path.chars().any(|c| c.is_control() || matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')) {
        return false;
    }
    path.split('/').all(|part| {
        let name = part.to_ascii_lowercase();
        let s = name.as_str();
        !s.is_empty()
            && !s.ends_with([' ', '.'])
            && s.len() <= 255
            && !s.starts_with(".git")
            && !s.starts_with(".env")
            && !s.starts_with("._")
            && !s.starts_with(".token")
            && !s.starts_with(".auth")
            && !s.starts_with(".private")
            && !s.starts_with(".bash")
            && !s.starts_with(".zsh")
            && !s.starts_with(".profile")
            && !s.starts_with(".npm")
            && !s.ends_with('~')
            && !s.ends_with(".xcuserstate")
            && !matches!(
                s,
                "wwwroot-cache"
                    | "obj"
                    | ".svelte-kit"
                    | ".nuxt"
                    | ".terraformrc"
                    | "cmakefiles"
                    | "__macosx"
                    | ".python-version"
                    | ".tool-versions"
                    | ".dir-locals.el"
                    | ".envrc"
                    | "authorized_keys"
                    | "known_hosts"
                    | "kubeconfig"
                    | "keyfile"
                    | "tokens.json"
                    | "keys.json"
                    | ".vault"
                    | "vault"
                    | ".history"
                    | ".ssh_config"
                    | ".devcontainer"
            )
            && !s.starts_with("id_rsa")
            && !s.starts_with("id_ed25519")
            && !s.starts_with("id_ecdsa")
            && ![
                "secret",
                "credential",
                "password",
                "private_key",
                "private-key",
                "apikey",
                "api_key",
                "access_token",
                "service-account",
                "serviceaccount",
                "auth.json",
                "token.json",
                ".local.",
            ]
            .iter()
            .any(|word| s.contains(word))
            && !matches!(
                s,
                "node_modules"
                    | "bower_components"
                    | "vendor"
                    | "pods"
                    | "target"
                    | "dist"
                    | "build"
                    | "out"
                    | "coverage"
                    | "deriveddata"
                    | "xcuserdata"
                    | "__pycache__"
                    | "venv"
                    | ".venv"
                    | ".gradle"
                    | ".build"
                    | ".swiftpm"
                    | ".next"
                    | ".nuxt"
                    | ".turbo"
                    | ".cache"
                    | ".cargo"
                    | ".yarn"
                    | ".pnpm-store"
                    | ".terraform"
                    | ".direnv"
                    | ".idea"
                    | ".vscode"
                    | ".neoism"
                    | ".ds_store"
                    | "thumbs.db"
                    | ".aws"
                    | ".ssh"
                    | ".gnupg"
                    | ".config"
                    | ".docker"
                    | ".kube"
                    | ".netrc"
                    | ".npmrc"
                    | ".pypirc"
                    | ".yarnrc.yml"
                    | "local.properties"
                    | "google-services.json"
                    | "googleservice-info.plist"
                    | "id_dsa"
                    | "cookies"
                    | "token"
                    | "tokens"
                    | "keychain"
            )
            && !matches!(
                s.rsplit('.').next(),
                Some(
                    "pem"
                        | "key"
                        | "p12"
                        | "pfx"
                        | "der"
                        | "jks"
                        | "keystore"
                        | "mobileprovision"
                        | "keychain"
                        | "crt"
                        | "cer"
                        | "kdbx"
                        | "tfstate"
                        | "tfvars"
                        | "env"
                        | "local"
                        | "log"
                        | "sqlite"
                        | "sqlite3"
                        | "db"
                        | "swp"
                        | "tmp"
                        | "pyc"
                        | "o"
                        | "dylib"
                        | "so"
                        | "class"
                        | "exe"
                        | "dll"
                        | "zip"
                        | "tar"
                        | "gz"
                        | "7z"
                )
            )
    })
}

pub(super) fn secret(data: &[u8]) -> bool {
    // A second guard for obvious secrets in otherwise eligible source or metadata.
    let lower = data.to_ascii_lowercase();
    lower.split(|b| *b == b'\n' || *b == 0).any(|line| {
        let Ok(text) = std::str::from_utf8(line) else {
            return false;
        };
        if text.contains("private key-----")
            || text.contains("private key block-----")
            || text.contains("authorization: bearer ")
            || text.contains("github_pat_")
            || text.contains("ghp_")
            || text.contains("glpat-")
            || text.contains("sk_live_")
            || text.contains("sk-proj-")
            || text.contains("xoxb-")
            || text.contains("sk-ant-")
            || text.contains("tskey-")
            || text.contains("aws_secret_access_key")
            || text.contains("akia") && text.len() >= 20
            || text
                .split("://")
                .skip(1)
                .any(|rest| rest.split('/').next().is_some_and(|a| a.contains('@')))
        {
            return true;
        }
        if let Some((name, value)) = text.split_once(['=', ':']) {
            let name = name.trim_end_matches([' ', '\'', '"']);
            return [
                "password",
                "passwd",
                "token",
                "api_key",
                "apikey",
                "api-key",
                "secret",
                "private_key",
            ]
            .iter()
            .any(|suffix| name.ends_with(suffix))
                && !value.trim().is_empty();
        }
        false
    })
}
