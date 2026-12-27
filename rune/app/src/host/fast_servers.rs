//! Invite parsing is client-side. Only desktop targets own relay and daemon lifetimes.
#[cfg(not(target_os = "ios"))]
#[path = "fast_servers/hosting.rs"]
mod hosting;
#[cfg(not(target_os = "ios"))]
pub use hosting::*;

/// Resolved invite metadata. Credential is the invite capability/password, NEVER
/// an OpenTunnel API token or daemon master token. Do not persist temporary joins.
pub struct FastJoin {
    pub endpoint: String,
    pub name: String,
    pub token: Option<String>,
    pub directory: Option<String>,
}
/// Accept complete HTTPS/WSS invite URLs, not a global name/subdomain lookup.
/// Capability fragments are stripped from the dial endpoint. Password supplied
/// by the user takes precedence; it is passed through the existing token flow.
pub fn normalize_fast_join(
    address: String,
    password: Option<String>,
) -> Result<FastJoin, String> {
    let mut url = url::Url::parse(address.trim())
        .map_err(|_| "Paste the complete OpenTunnel HTTPS or WSS invite URL")?;
    if !matches!(url.scheme(), "https" | "wss")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
    {
        return Err("Fast Join requires a complete HTTPS/WSS invite without userinfo or a custom port".into());
    }
    if !matches!(url.path(), "" | "/" | "/session") {
        return Err("Fast Join invite must point to / or /session".into());
    }
    let name = url
        .query_pairs()
        .find(|(key, _)| key == "name")
        .map(|(_, value)| value.into_owned())
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| url.host_str().unwrap().to_owned());
    if url.query_pairs().any(|(k, _)| k != "name") {
        return Err("Unexpected query parameter in Fast Join invite".into());
    }
    let capability = match url.fragment() {
        None => None,
        Some(fragment) => {
            let token = fragment
                .strip_prefix("neoism-fast=")
                .ok_or("Invalid Fast Join invite fragment")?;
            if token.len() != 64 || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err("Invalid Fast Join capability".into());
            }
            Some(token.to_owned())
        }
    };
    url.set_fragment(None);
    url.set_query(None);
    url.set_scheme("wss")
        .map_err(|_| "Invalid Fast Join scheme")?;
    url.set_path("/session");
    if password
        .as_ref()
        .is_some_and(|p| p.is_empty() || p.len() > 1024)
    {
        return Err("Invalid Fast Join password".into());
    }
    Ok(FastJoin {
        endpoint: url.to_string(),
        name,
        token: password.or(capability),
        directory: None,
    })
}