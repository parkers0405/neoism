fn main() -> anyhow::Result<()> {
    // Keep even incidental host service discovery away from real user data.
    let home = tempfile::tempdir()?;
    for name in ["HOME", "XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_CACHE_HOME", "XDG_STATE_HOME"] {
        std::env::set_var(name, home.path());
    }
    tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()?
        .block_on(neoism_agent_server::run_reviewed_store_smoke())
}