use super::*;
use neoism_protocol::all_devices::Feature;
use std::collections::BTreeMap;

fn label(feature: Feature) -> &'static str {
    match feature {
        Feature::History => "Chat history",
        Feature::Cabinet => "Cabinet",
        Feature::Preferences => "Portable preferences",
        Feature::Compute => "Remote compute",
        Feature::Files => "Matching project file sync",
    }
}

pub(super) fn page(app: &App, settings: &Settings, s: f32) -> El {
    let policy = &app.mobile_pairing.policy;
    let p = app.pal;
    let note = |message: &'static str| text(message).font(app.ty.chat_sized(13.0)).color(rgb(p.dim)).wrap();
    let compact = app.window[0] < 768.0;
    let mut page = col().w_full().child(app.linked_devices(compact))
        .child(mobile_toggle(app, s, "all-devices-toggle", "All Devices", policy.enabled)
            .mt(16.0).on_press(App::toggle_all_devices))
        .child_if(!policy.enabled, || note("Paused. Your choices below are saved.").mt(6.0));
    for feature in Feature::ALL {
        if cfg!(target_os = "ios") && feature != Feature::Compute { continue; }
        let selected = policy.selected(feature);
        page = page.child(mobile_toggle(app, s, feature.key(), label(feature), selected).h(if compact { 44.0 } else { 38.0 })
            .on_press(move |a: &mut App| a.save_device_choice(&format!("agent.{}", feature.key()), !selected)));
    }
    if cfg!(target_os = "ios") {
        return page.child(note("This phone does not sync files, history, Cabinet or preferences. Manage those on each desktop."));
    }
    page = page.child(row().key("settings-unsync").label("Unsync this computer").w_full().h(44.0)
        .px(6.0).center_y().radius(6.0).hover(rgb(p.hover))
        .child(text(if app.unsync.is_some() { "Unsync in progress…" } else { "Unsync this computer" })
            .font(app.ty.sans(14.0, 550.0)).color(rgb(p.red)).grow(1.0))
        .child(feather::view(app, Icon::Right, 14.0, p.dim)).on_press(App::confirm_device_unsync));
    page = page.child(note("File sync includes deletions and commits on matching branches. Moving Neo requires history and compute.").mt(10.0))
        .child(text("Project exceptions").mt(24.0).mb(6.0).font(app.ty.sans(15.0, 600.0)).color(rgb(p.fg)))
        .child(note("Off excludes a repository. On follows the switches above."));

    let mut projects = BTreeMap::new();
    for source in app.device_sources() {
        for thread in source.summaries().chain(source.offices()) {
            if let (Some(key), Some(dir)) = (&thread.git_repo_key, &thread.directory) {
                projects.entry(key).or_insert((source.name, dir.as_str()));
            }
        }
    }
    for key in policy.project_keys() { projects.entry(key).or_insert(("", "Saved repository")); }
    // Never splice a free-form catalog value into a dotted config path.
    projects.retain(|key, _| key.strip_prefix("git:v1:").is_some_and(|id|
        id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())));
    if projects.is_empty() { return page.child(note("No Git projects found yet. Open a project chat to list it here.")); }
    for (key, (host, directory)) in projects {
        let open = settings.device_project.as_ref() == Some(key);
        let project = key.clone();
        let features = [Feature::History, Feature::Cabinet, Feature::Compute, Feature::Files];
        let count = features.iter().filter(|&&f| !policy.project_selected(f, key)).count();
        page = page.child(row().key(format!("devices-{key}")).w_full().px(6.0).h(48.0).gap(8.0).center_y().hover(rgb(p.hover))
            .child(text(if host.is_empty() { directory.to_owned() } else { format!("{host}: {directory}") })
                .font(app.ty.sans(14.0, 550.0)).color(rgb(p.fg)).grow(1.0).shrink().truncate())
            .child(text(format!("{} · {count} off", &key[7..15])).font(app.ty.chat_sized(12.0)).color(rgb(p.dim)))
            .child(feather::view(app, if open { Icon::Down } else { Icon::Right }, 14.0, p.dim))
            .on_press(move |a: &mut App| if let Some(settings) = &mut a.settings {
                settings.device_project = (!open).then(|| project.clone());
            }));
        if !open { continue; }
        for feature in features {
            let selected = policy.project_selected(feature, key);
            let path = format!("agent.project-sync.{key}.{}", feature.key());
            page = page.child(mobile_toggle(app, s, feature.key(), label(feature), selected).key(path.clone())
                .on_press(move |a: &mut App| a.save_device_choice(&path, !selected)));
        }
    }
    page
}