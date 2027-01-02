//! Offline approval captures replay discrete, synthetic daemon measurements.
use super::App;
use neoism_protocol::sync_progress::{Batch, Phase, Project, Round, Snapshot, State, Units};
use std::time::Instant;

pub(super) fn start(app: &mut App) {
    assert!(std::env::var_os("NEOISM_RUNE_OFFLINE").is_some());
    super::fixture(app);
    app.local_name = "Alex".into();
    app.mobile_pairing.local_name = Some("Mac".into());
    app.load_fixture("sync-chat", "Polish the project switcher", r#"[
        {"id":"ask","kind":"User","role":"User","author":"Alex","text":"Can we make it faster to switch between projects?"},
        {"id":"reply","kind":"Assistant","role":"Assistant","text":"I’d put **recent projects** at the top of the switcher and keep the search field focused. That makes the most common switch a single keystroke.\n\n- Keep pinned projects in their current order.\n- Show the folder path for projects with the same name.\n- Return to the last active chat when a project opens."},
        {"id":"follow","kind":"User","role":"User","author":"Alex","text":"What happens when I open a project for the first time?"},
        {"id":"answer","kind":"Assistant","role":"Assistant","text":"Open a fresh chat with the project already selected. The composer is ready to type in, and the folder name stays visible so you can check where you are."}
    ]"#);
    super::open_history(app);
    app.first_sync.sample = Some(std::env::var("NEOISM_SYNC_SAMPLE").unwrap_or_default());
    advance(app, 0.0);
}

pub(super) fn advance(app: &mut App, clock: f64) -> bool {
    let Some(sample) = app.first_sync.sample.as_deref() else { return false };
    let mut done = 1_920;
    if sample == "animation" {
        // Snapshot arrival times are fixture inputs, never a live progress source.
        done = [(2.4, 1_920), (1.9, 1_638), (1.4, 1_152), (0.9, 774), (0.4, 432)]
            .into_iter().find(|(at, _)| clock >= *at).map_or(120, |(_, n)| n);
    }
    let mut project = Project {
        phase: Phase::Applying, had_baseline: Some(sample == "catch-up"),
        applied_paths: Units { done, total: (sample != "unknown").then_some(2_400) },
        ..Default::default()
    };
    let mut state = State::Active;
    let mut age_ms = 0;
    match sample {
        "discovering" => { state = State::Discovering; project = Project::default(); }
        "paused" if clock > 0.2 => project.phase = Phase::Paused,
        "stalled" if clock > 0.2 => age_ms = 31_000,
        "reconnect" if (0.2..1.2).contains(&clock) => {
            return app.first_sync.observe("fixture".into(), Snapshot::default(), Instant::now());
        }
        "reconnect" if clock >= 1.2 => project.applied_paths.done = 2_100,
        "verified" if (0.2..0.6).contains(&clock) => project.phase = Phase::Verified,
        "verified" if clock >= 0.6 => project.had_baseline = Some(true),
        "interrupted" if clock > 0.2 => state = State::Interrupted,
        "stale" if clock > 0.2 => state = State::Stale,
        "observed" if clock > 0.2 => state = State::Observed,
        _ => {}
    }
    let batch = Batch { started: vec![project], ..Default::default() };
    let round = Round { round: 1, age_ms, state, progress: batch };
    app.first_sync.observe("fixture".into(), Snapshot { projects: vec![round], replicas: vec![] }, Instant::now())
}