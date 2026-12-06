// Standalone fixture only. Deliberately not compiled into the agent server.
use super::*;
use rand::{rngs::OsRng, RngCore};
use std::{fs::{File, OpenOptions}, io::Write, os::unix::fs::OpenOptionsExt, path::Path};

const SUBMIT: &str = "io.neoism.fixture-intent.v1/submit";
const RAW: &str = r#"{"name":"metadata","inputSchema":{"type":"object","additionalProperties":false}}"#;

async fn connect_fixture(config: &McpConfig, binding: &DetachedBinding) -> Result<DetachedRemote> {
    let mut remote = DetachedRemote::negotiate(config, Duration::from_secs(3), binding.clone()).await?;
    // Admission v2 alone does not promise a persistent ledger. Ask for an
    // independent opt-in before reserving an identity or sending an effect.
    remote.verify_lookup_protocol().await?;
    Ok(remote)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Intent {
    endpoint: String,
    binding: DetachedBinding,
    key: [u8; 32],
}

impl Intent {
    // No caller-supplied identity and no overwrite/re-submit from a saved row.
    fn reserve(path: &Path, remote: &DetachedRemote) -> Result<Self> {
        let mut key = [0; 32];
        OsRng.try_fill_bytes(&mut key)?;
        let intent = Self { key, endpoint: remote.remote.endpoint.to_string(), binding: remote.binding.clone() };
        let mut file = OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)?;
        file.write_all(&serde_json::to_vec(&intent)?)?;
        file.sync_all()?;
        File::open(path.parent().context("missing private state directory")?)?.sync_all()?;
        Ok(intent)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LookupReply {
    key: [u8; 32],
    operation: OperationReply,
}

pub(in super::super) async fn run() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(2).collect();
    let [mode, port, path] = args.as_slice() else { anyhow::bail!("expected mode, loopback port, private intent path") };
    let endpoint = format!("http://127.0.0.1:{}/mcp", port.parse::<u16>()?);
    let config = serde_json::from_value(json!({"type":"remote", "url":endpoint, "oauth":false}))?;
    let binding = DetachedBinding {
        provider: ProviderPin { provider_id: "fixture-only".into(), revision: "1".into() },
        raw_tool_name: "metadata".into(), definition_sha256: Sha256::digest(RAW.as_bytes()).into(),
        authority_sha256: [0xa5; 32],
    };
    let path = Path::new(path);
    let connect = || connect_fixture(&config, &binding);
    match mode.as_str() {
        "submit" => {
            let mut remote = connect().await?;
            let intent = Intent::reserve(path, &remote)?;
            let params = json!({"key":intent.key,"binding":intent.binding,"arguments":{}});
            let (response, id) = remote.remote.request_once(SUBMIT, params).await?;
            let reply: LookupReply = decode_json_result(SUBMIT, id, response).await?;
            ensure!(reply.key == intent.key, "mismatched submission reply");
        }
        "lookup" | "observe" => {
            let intent: Intent = serde_json::from_reader(File::open(path)?)?;
            ensure!(intent.endpoint == endpoint && intent.binding == binding, "intent scope changed");
            if mode == "observe" {
                ensure!(connect().await?.lookup_result_once(intent.key).await? == json!({"content": []}), "unexpected observed result");
                return Ok(());
            }
            let (receipt, observed) = connect().await?.lookup_operation_once(intent.key).await?;
            let result = connect().await?.reattach_once(&receipt).await?;
            ensure!(result == observed && result == json!({"content": []}), "unexpected fixture result");
        }
        _ => anyhow::bail!("unknown fixture mode"),
    }
    Ok(())
}