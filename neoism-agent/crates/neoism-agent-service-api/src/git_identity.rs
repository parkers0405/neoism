use sha2::{Digest, Sha256};

// Accept only unambiguous repository-local declarations. Do not load includes,
// global configuration, credential helpers or URL rewrite rules.
pub fn from_config(text: &str) -> Option<String> {
    let mut origin = false;
    let mut fetch = false;
    let mut result = None;
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with(['#', ';']) {
            continue;
        }
        if line.ends_with('\\') {
            return None;
        }
        if line.starts_with('[') {
            let header = line.strip_prefix('[')?.strip_suffix(']')?.trim();
            let kind = header.split([' ', '\t', '.']).next()?;
            if ["include", "includeIf", "url"]
                .iter()
                .any(|k| kind.eq_ignore_ascii_case(k))
            {
                return None;
            }
            let subsection = header[kind.len()..].trim();
            origin = kind.eq_ignore_ascii_case("remote")
                && matches!(subsection, "\"origin\"" | ".origin");
        } else if origin {
            let (name, value) = line.split_once('=')?;
            if !name.trim().eq_ignore_ascii_case("url")
                && !name.trim().eq_ignore_ascii_case("pushurl")
            {
                continue;
            }
            let value = value.trim();
            let url = value
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .unwrap_or(value);
            let key = remote_key(url)?;
            fetch |= name.trim().eq_ignore_ascii_case("url");
            if result.as_ref().is_some_and(|old| old != &key) {
                return None;
            }
            result = Some(key);
        }
    }
    result.filter(|_| fetch)
}

fn remote_key(raw: &str) -> Option<String> {
    if raw.contains(['?', '#', '\\', '"'])
        || raw.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return None;
    }
    let (host, port, path) = if let Some((_, rest)) = raw.split_once("://") {
        let url = url::Url::parse(raw).ok()?;
        let default = match url.scheme() {
            "https" => 443,
            "ssh" => 22,
            _ => return None,
        };
        let port = match url.port() {
            Some(0) => return None,
            Some(p) if p != default => format!(":{}:{p}", url.scheme()),
            _ => String::new(),
        };
        let (authority, path) = rest.split_once('/')?;
        if authority.is_empty() || authority.ends_with(':') {
            return None;
        }
        (url.domain()?.to_ascii_lowercase(), port, path)
    } else {
        let (authority, path) = raw.split_once(':')?;
        if authority.contains('/') || authority.matches('@').count() > 1 {
            return None;
        }
        (
            authority.rsplit('@').next()?.to_ascii_lowercase(),
            String::new(),
            path.strip_prefix('/').unwrap_or(path),
        )
    };
    let path = path.trim_end_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    if !host.contains('.')
        || host.parse::<std::net::IpAddr>().is_ok()
        || host.split('.').any(|s| {
            s.is_empty() || !s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
        || !path.contains('/')
        || path.split('/').any(|s| {
            matches!(s, "" | "." | "..")
                || !s
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-._~".contains(&b))
        })
    {
        return None;
    }
    // Preserve case-sensitive namespaces and distinguish non-default services.
    let digest = Sha256::digest(format!("{host}{port}/{path}"));
    Some(format!("git:v1:{digest:x}"))
}
