//! Never use a peer-provided host name, user ID or platform as proof of ownership.
use super::*;
use serde_json::Value;
use std::{net::IpAddr, time::Instant};

fn computer(node: &Value) -> bool {
    matches!(node["OS"].as_str(), Some("macOS" | "darwin" | "windows" | "linux"))
        && node["Tags"].as_array().is_none_or(Vec::is_empty)
        && node["Expired"] != true
        && node["ID"].as_str().is_some_and(|id| !id.is_empty())
}

// Indices identify a single Peer entry within one status snapshot, never across
// snapshots. An inbound connection and its reciprocal saved pairing may use
// different addresses of that node (e.g. Tailscale IPv4 and IPv6).
type DesktopAddresses = BTreeMap<IpAddr, usize>;

async fn verified() -> Result<DesktopAddresses> {
    use tokio::io::AsyncReadExt;
    for cli in crate::tailnet::cli_candidates() {
        let mut cmd = tokio::process::Command::new(cli);
        cmd.args(["status", "--json"]).kill_on_drop(true).stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null()).stdout(std::process::Stdio::piped());
        #[cfg(windows)]
        cmd.creation_flags(0x08000000);
        let Ok(mut child) = cmd.spawn() else { continue };
        let mut data = Vec::new();
        let mut stdout = child.stdout.take().ok_or_else(|| anyhow::anyhow!("no status"))?;
        (&mut stdout).take(4 << 20).read_to_end(&mut data).await?;
        ensure!(data.len() < 4 << 20);
        if !child.wait().await?.success() { continue; }
        let status: Value = serde_json::from_slice(&data)?;
        let me = &status["Self"];
        ensure!(status["BackendState"] == "Running" && computer(me) && me["UserID"].as_u64().is_some_and(|u| u > 0));
        let mut all = BTreeSet::new();
        let mut allowed = DesktopAddresses::new();
        for (index, node) in status["Peer"].as_object().into_iter().flat_map(|p| p.values()).enumerate() {
            for addr in node["TailscaleIPs"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                let ip = addr.parse::<IpAddr>()?;
                ensure!(all.insert(ip));
                if computer(node) && node["ID"] != me["ID"] && node["UserID"] == me["UserID"] {
                    allowed.insert(ip, index);
                }
            }
        }
        return Ok(allowed);
    }
    anyhow::bail!("no local tailnet identity")
}

async fn desktops() -> std::sync::Arc<DesktopAddresses> {
    type Cache = Option<(Instant, std::sync::Arc<DesktopAddresses>)>;
    static STATUS: tokio::sync::Mutex<Cache> = tokio::sync::Mutex::const_new(None);
    let mut cache = STATUS.lock().await;
    if let Some((at, ips)) = cache.as_ref() {
        if at.elapsed() < Duration::from_secs(5) { return ips.clone(); }
    }
    let ips = timeout(Duration::from_secs(3), verified()).await.ok().and_then(Result::ok).unwrap_or_default();
    let ips = std::sync::Arc::new(ips);
    *cache = Some((Instant::now(), ips.clone()));
    ips
}

pub(crate) async fn desktop(ip: IpAddr) -> bool {
    desktops().await.contains_key(&ip)
}

pub(super) async fn same_desktop_as(ip: IpAddr) -> impl Fn(IpAddr) -> bool {
    let ips = desktops().await;
    move |other| ips.get(&ip).is_some_and(|id| ips.get(&other) == Some(id))
}