//! Window-local history projection. Never copy remote sessions into the selected
//! host's threads, draft picker, slash commands, or workspace project list.
use super::{projects::{ALL_PROJECTS, ProjectRow}, sidebar::{ConvRow, project_name}};
use crate::{app::App, workspace::devices::Source};
use neoism_protocol::agent::ThreadSummary;
use std::{cmp::Reverse, collections::{HashMap, HashSet}};

type Chat<'a> = (Source<'a>, &'a ThreadSummary);

#[derive(Default)]
pub(super) struct Group<'a> {
    chats: Vec<Chat<'a>>,
    copies: Vec<&'a neoism_protocol::office_sync::Entry>,
    pub(super) paths: Vec<(Source<'a>, &'a str)>,
    label: String,
    latest: u64,
}

impl Group<'_> {
    fn title(&self) -> String {
        let dir = self.paths.first().map(|p| p.1).or_else(|| self.copies.first().map(|c| c.directory.as_str())).unwrap_or_default();
        if dir.is_empty() { "No project".into() } else { project_name(dir) }
    }

    fn devices(&self) -> String {
        let mut names = Vec::new();
        for (source, _) in &self.paths {
            if !names.contains(&source.name) { names.push(source.name); }
        }
        names.join(", ")
    }
}

impl App {
    pub(super) fn device_groups(&self) -> Vec<(String, Group<'_>)> {
        let mut chats: Vec<Chat> = Vec::new();
        let mut seen = HashMap::new();
        let mut identities = HashMap::new();
        for source in self.device_sources().filter(|s| s.online) {
            for t in source.summaries().chain(source.offices()) {
                if t.agent.as_deref() == Some("neo") || source.personal_id == Some(&t.session_id) { continue; }
                if let (Some(path), Some(key)) = (t.directory.as_deref(), t.git_repo_key.as_deref().filter(|k| !k.trim().is_empty())) {
                    identities.entry((source.host, path)).and_modify(|prior: &mut Option<&str>| {
                        if *prior != Some(key) { *prior = None; }
                    }).or_insert(Some(key));
                }
                let pos = *seen.entry((source.host, &t.session_id)).or_insert(chats.len());
                if pos == chats.len() { chats.push((source, t)); continue; }
                let (prior, old) = chats[pos];
                // Prefer the actual open tab over a dashboard copy, without losing
                // manual pin order or counting two tabs on a host as two devices.
                if prior.id != source.id && !prior.has_tab(&t.session_id) && source.has_tab(&t.session_id) {
                    chats[pos] = (source, t);
                } else if prior.id == source.id && ((!old.pinned && t.pinned) || (!old.pinned && old.git_repo_key.is_none() && t.git_repo_key.is_some())) {
                    chats[pos].1 = t;
                }
            }
        }
        let mut groups: HashMap<String, Group> = HashMap::new();
        for (source, t) in chats {
            let path = t.directory.as_deref().unwrap_or_default();
            // An office outside loaded pages can use a key attested for that exact
            // checkout on its own host. Never compare directories across hosts.
            let repo = t.git_repo_key.as_deref().filter(|k| !k.trim().is_empty()).or_else(|| {
                source.office(&t.session_id, path)?;
                identities.get(&(source.host, path)).copied().flatten()
            });
            let key = match repo {
                Some(key) => format!("repo:{key}"),
                None => format!("folder:{}:{}:{path}", source.host.len(), source.host),
            };
            let group = groups.entry(key).or_default();
            if !group.paths.iter().any(|(s, p)| s.host == source.host && *p == path) { group.paths.push((source, path)); }
            group.latest = group.latest.max(t.updated_at);
            group.chats.push((source, t));
        }
        let live: HashSet<_> = self.device_sources().filter(|s| s.online).flat_map(|s| s.offices().filter_map(move |t|
            s.office_identity(&t.session_id, t.directory.as_deref()?).map(|(_, id)| id))).collect();
        let live_sources: HashSet<_> = self.device_sources().filter(|s| s.online).flat_map(|s| s.summaries().filter_map(|t| t.source_id.as_deref())).collect();
        for copy in &self.mobile_pairing.copies.entries {
            if !live.contains(copy.office.id().as_str()) && !live_sources.contains(copy.office.source_id().as_str()) {
                groups.entry(format!("repo:{}", copy.office.git_repo_key)).or_default().copies.push(copy);
            }
        }
        let mut groups: Vec<_> = groups.into_iter().collect();
        groups.sort_by(|(a, x), (b, y)| y.latest.cmp(&x.latest).then(a.cmp(b)));
        let mut counts = HashMap::new();
        for (_, group) in &mut groups {
            group.paths.sort_by_key(|(source, path)| (source.host != "local", source.host, *path));
            group.label = group.title();
            *counts.entry(group.label.clone()).or_insert(0) += 1;
        }
        let mut used = HashSet::new();
        for (_, group) in &mut groups {
            if counts[&group.label] > 1 && group.paths.len() == 1 {
                group.label = format!("{} · {}", group.label, group.devices());
            }
            if !used.insert(group.label.clone()) {
                let base = group.label.clone();
                let mut i = 2;
                while !used.insert(format!("{base} ({i})")) { i += 1; }
                group.label = format!("{base} ({i})");
            }
        }
        groups
    }

    pub(super) fn device_project_rows(&self) -> Vec<ProjectRow> {
        let selected = self.mobile_pairing.project.as_deref();
        let mut rows = vec![ProjectRow { value: ALL_PROJECTS.into(), title: "All Projects".into(),
            description: "All Devices".into(), footer: String::new(), current: selected.is_none(), disabled: false, removal: None }];
        for (value, mut group) in self.device_groups() {
            // Apply exclusions to the switcher only. A merged repository is not a
            // single checkout; never remove another host's path with one click.
            let had_paths = !group.paths.is_empty();
            let identity = |s: &Source<'_>| super::task_state::identity(s.selection, cfg!(target_os = "ios"));
            group.paths.retain(|(s, path)| !self.hidden_projects.contains(&identity(s), path));
            if had_paths && group.paths.is_empty() { continue; }
            let removal = match group.paths.as_slice() {
                [(s, path)] if *path != "/" && crate::startup::absolute(path) => Some((identity(s), (*path).to_owned())),
                _ => None,
            };
            rows.push(ProjectRow { current: selected == Some(&value), value, title: group.label,
                description: group.paths.iter().map(|(_, path)| *path).collect::<Vec<_>>().join(" · "),
                footer: group.paths.iter().map(|(s, _)| s.name).collect::<Vec<_>>().join(" "), disabled: false, removal });
        }
        rows
    }

    pub(super) fn panel_rows(&self) -> Vec<ConvRow<'_>> {
        if !self.mobile_pairing.all { return self.conversation_rows(); }
        let query = self.conv_query.text.trim().to_lowercase();
        let hit = |text: &str| query.is_empty() || text.to_lowercase().contains(&query);
        let mut rows = Vec::new();
        let mut visible = HashSet::new();
        let leader = self.leader_source();
        if hit("Neo") || hit("Supreme Leader") || leader.is_some_and(|s| hit(s.neo)) {
            rows.push(ConvRow::DeviceNeo(leader));
        }
        for (key, mut group) in self.device_groups() {
            if self.mobile_pairing.project.as_ref().is_some_and(|filter| *filter != key) { continue; }
            let project_hit = group.paths.iter().any(|(_, dir)| hit(dir));
            group.chats.retain(|(source, t)| {
                let office = |id| source.office(id, t.directory.as_deref().unwrap_or_default()).is_some_and(|(_, m)| hit(&m.name));
                project_hit || hit(source.name) || hit(&t.title) || office(&t.session_id)
                    || source.families.roster(&t.session_id).iter().any(|m| office(&m.id))
            });
            group.copies.retain(|e| hit(&e.directory) || hit(&e.office.profile.name) || hit(&e.office.origin_id));
            if group.chats.is_empty() && group.copies.is_empty() { continue; }
            let open = !query.is_empty() || !self.collapsed_projects.contains(&key);
            rows.push(ConvRow::Project { label: group.label, directory: key, open });
            if !open { continue; }
            group.chats.sort_by_cached_key(|(s, t)| {
                let governor = s.office(&t.session_id, t.directory.as_deref().unwrap_or_default()).is_some_and(|(g, _)| g);
                let minister = s.office(&t.session_id, t.directory.as_deref().unwrap_or_default()).is_some();
                let rank = if governor { 0 } else if t.pinned { 1 } else if minister { 2 } else { 3 };
                (rank, Reverse(if rank == 1 { 0 } else { t.updated_at }))
            });
            let mut offices = HashSet::new();
            for c in &group.copies {
                if c.office.kind == neoism_protocol::office_sync::Kind::Governor { rows.push(ConvRow::Copy(c)); }
            }
            for (source, thread) in group.chats {
                let dir = thread.directory.as_deref().unwrap_or_default();
                if let Some(key) = source.office_identity(&thread.session_id, dir) && !offices.insert(key) { continue; }
                if !visible.insert((source.host, thread.session_id.as_str())) { continue; }
                rows.push(ConvRow::Thread { thread, nested: true, source: Some(source) });
                let children: Vec<_> = source.families.roster(&thread.session_id).iter()
                    .filter(|m| source.families.sidebar_visible(m) || source.office(&m.id, dir).is_some())
                    .filter(|m| source.office_identity(&m.id, dir).is_none_or(|key| offices.insert(key)))
                    .filter(|m| visible.insert((source.host, m.id.as_str()))).collect();
                for (i, member) in children.iter().enumerate() {
                    let runs_on = |level| children[i+1..].iter().take_while(|m| m.depth >= level).any(|m| m.depth == level);
                    rows.push(ConvRow::Child { member, root: &thread.session_id, nested: true, last: !runs_on(member.depth),
                        through: (1..member.depth).filter(|d| runs_on(*d)).collect(), source: Some((source, dir)) });
                }
            }
            for c in group.copies {
                if c.office.kind != neoism_protocol::office_sync::Kind::Governor { rows.push(ConvRow::Copy(c)); }
            }
            for (source, path) in group.paths {
                let directory = path.trim_end_matches('/');
                if query.is_empty() && source.catalog.more_in(directory) {
                    rows.push(ConvRow::More { directory: directory.to_owned(), source: Some(source) });
                }
            }
        }
        rows
    }
}