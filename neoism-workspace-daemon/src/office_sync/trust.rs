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

async fn verified() -> Result<BTreeSet<IpAddr>> {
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
        let mut allowed = BTreeSet::new();
        for node in status["Peer"].as_object().into_iter().flat_map(|p| p.values()) {
            for addr in node["TailscaleIPs"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                let ip = addr.parse::<IpAddr>()?;
                ensure!(all.insert(ip));
                if computer(node) && node["ID"] != me["ID"] && node["UserID"] == me["UserID"] {
                    allowed.insert(ip);
                }
            }
        }
        return Ok(allowed);
    }
    anyhow::bail!("no local tailnet identity")
}

pub(crate) async fn desktop(ip: IpAddr) -> bool {
    type Cache = Option<(Instant, BTreeSet<IpAddr>)>;
    static STATUS: tokio::sync::Mutex<Cache> = tokio::sync::Mutex::const_new(None);
    let mut cache = STATUS.lock().await;
    if let Some((at, ips)) = cache.as_ref() {
        if at.elapsed() < Duration::from_secs(5) { return ips.contains(&ip); }
    }
    let ips = timeout(Duration::from_secs(3), verified()).await.ok().and_then(Result::ok).unwrap_or_default();
    let ok = ips.contains(&ip);
    *cache = Some((Instant::now(), ips));
    ok
}