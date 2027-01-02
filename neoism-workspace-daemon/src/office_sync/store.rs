use super::*;
use neoism_protocol::office_sync::{Office, Operation, Reply, Request};

pub(super) fn allowed(policy: &Policy, office: &Office) -> bool {
    policy.allows_project(Feature::for_office(office.kind), &office.git_repo_key)
}

pub(super) type Projects = BTreeMap<String, String>;

fn canonical(path: &Path) -> bool {
    #[cfg(windows)]
    let actual = dunce::canonicalize(path);
    #[cfg(not(windows))]
    let actual = path.canonicalize();
    path.is_absolute() && actual.is_ok_and(|v| v.as_os_str() == path.as_os_str()) && path.is_dir()
}

fn identity(dir: &Path) -> Option<String> {
    if dir.parent().is_none() || !canonical(dir) || !canonical(&dir.join(".git")) { return None; }
    crate::agent::catalog_git::from_config(&pairing::read(&dir.join(".git/config"), 256 << 10)?)
}

pub(super) async fn projects(scope: Option<&Path>) -> Result<Projects> {
    let choices = tokio::task::spawn_blocking(policy).await?;
    if !choices.allows(Feature::History) && !choices.allows(Feature::Cabinet) { return Ok(Projects::new()); }
    let paths = timeout(Duration::from_secs(6), crate::agent::sync_projects()).await?
        .ok_or_else(|| anyhow::anyhow!("catalog unavailable"))?;
    ensure!(paths.len() <= 4096);
    let scope = scope.map(Path::to_owned);
    tokio::task::spawn_blocking(move || {
        let mut projects = Projects::new();
        let mut seen = BTreeSet::new();
        let mut ambiguous = BTreeSet::new();
        for path in paths {
            let dir = Path::new(&path);
            if scope.as_ref().is_some_and(|root| !dir.starts_with(root)) || projects.contains_key(&path) { continue; }
            if let Some(key) = identity(dir) {
                if !seen.insert(key.clone()) { ambiguous.insert(key.clone()); }
                projects.insert(path, key);
            }
        }
        projects.retain(|_, key| !ambiguous.contains(key));
        ensure!(projects.len() <= 1024);
        Ok(projects)
    }).await?
}

pub(super) struct Local {
    pub projects: Projects,
    pub peer: String,
    pub(super) device: Option<String>,
    pub(super) grant: Option<String>,
    url: reqwest::Url,
    http: reqwest::Client,
}

impl Local {
    pub fn new(peer: String, projects: Projects, device: Option<String>, grant: Option<String>) -> Result<Self> {
        let (url, http) = Self::bridge("/v2/office-sync")?;
        Ok(Self { projects, peer, device, grant, url, http })
    }

    pub(super) fn bridge(path: &str) -> Result<(reqwest::Url, reqwest::Client)> {
        let mut url = reqwest::Url::parse(&crate::agent::configured_agent_server())?;
        ensure!(url.scheme() == "http" && url.username().is_empty() && url.password().is_none()
            && url.query().is_none() && url.fragment().is_none() && url.path() == "/");
        if url.host_str() == Some("localhost") { url.set_host(Some("127.0.0.1"))?; }
        ensure!(matches!(url.host(), Some(url::Host::Ipv4(ip)) if ip.is_loopback())
            || matches!(url.host(), Some(url::Host::Ipv6(ip)) if ip.is_loopback()));
        url.set_path(path);
        let http = reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(10)).build()?;
        Ok((url, http))
    }

    pub async fn verify(&self, key: Option<&str>) -> Result<Policy> {
        let device = self.device.clone();
        let grant = self.grant.clone();
        let peer = self.peer.clone();
        let root = key.map(|k| self.directory(k).map(|p| (p.to_owned(), k.to_owned()))).transpose()?;
        tokio::task::spawn_blocking(move || {
            if let Some(id) = device {
                ensure!(pairing::devices().get(&id).is_some_and(|d| d.peer == peer && d.grant == grant));
            } else {
                ensure!(enabled());
                ensure!(crate::server::mobile_device::office_upgrade::grants().iter().any(|(id,scope,binding)| {
                    *id == peer && *binding == grant && root.as_ref().is_none_or(|(path, _)| Path::new(path).starts_with(scope))
                }));
            }
            if let Some((path, key)) = root { ensure!(identity(Path::new(&path)).as_ref() == Some(&key)); }
            Ok(policy())
        }).await?
    }

    pub fn directory(&self, key: &str) -> Result<&str> {
        self.projects.iter().find_map(|(dir,k)| (key == k).then_some(dir.as_str()))
            .ok_or_else(|| anyhow::anyhow!("unknown office project"))
    }

    pub async fn call(&self, op: Operation) -> Result<Reply> {
        let _participation = super::unsync::BRIDGE.try_read()?;
        let office = match &op {
            Operation::Catalog | Operation::ProjectCatalog | Operation::Replicas => None,
            Operation::NeoCursor | Operation::NeoExport { .. } | Operation::NeoApply { .. } => {
                ensure!(self.grant.is_some());
                None
            }
            Operation::NeoSources { .. } | Operation::Revoke => anyhow::bail!("local maintenance only"),
            Operation::Cursor { office } | Operation::Pull { office, .. } | Operation::Ack { office, .. }
            | Operation::History { office, .. } => Some(office),
            Operation::Apply { page, directory } => {
                ensure!(self.directory(&page.office.git_repo_key)? == directory);
                Some(&page.office)
            }
        };
        let choices = self.verify(office.map(|o| o.git_repo_key.as_str())).await?;
        ensure!(office.is_none_or(|o| allowed(&choices, o)));
        let neo = matches!(op, Operation::NeoCursor | Operation::NeoExport { .. } | Operation::NeoApply { .. });
        ensure!(!neo || choices.allows(Feature::History));
        let projects = if neo { Projects::new() } else { self.projects.clone() };
        let limit = if matches!(op, Operation::NeoExport { .. }) { neoism_protocol::office_sync::MAX_NEO_ENVELOPE } else { 2 * LIMIT };
        let mut reply = self.request(op, projects, limit).await?;
        if let Reply::Catalog { entries } | Reply::Replicas { entries } = &mut reply {
            let choices = self.verify(None).await?;
            entries.retain(|entry| allowed(&choices, &entry.office));
        }
        Ok(reply)
    }

    pub(super) async fn request(&self, op: Operation, projects: Projects, limit: usize) -> Result<Reply> {
        let request = Request { op, peer: self.peer.clone(), projects };
        let auth = crate::server::mint_system_agent_credential().map_err(|_| anyhow::anyhow!("no local agent"))?;
        let mut response = self.http.post(self.url.clone()).bearer_auth(auth).json(&request).send().await?;
        ensure!(response.status().is_success());
        let mut data = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            ensure!(data.len() + chunk.len() <= limit);
            data.extend_from_slice(&chunk);
        }
        Ok(serde_json::from_slice(&data)?)
    }
}

// A confirmed rejection can arrive after the grant has disappeared locally.
// Only a local credential event or an authenticated pinned 401 reaches here.
pub(crate) async fn revoke(peer: String) -> Result<()> {
    let _participation = super::unsync::BRIDGE.read().await;
    let local = Local::new(peer, Projects::new(), None, None)?;
    ensure!(matches!(local.request(Operation::Revoke, Projects::new(), 2 * LIMIT).await?, Reply::Acked));
    Ok(())
}