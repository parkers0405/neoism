//! Shared with Unix senders so unsafe Windows names never reach the data phase.
use super::*;

pub(super) fn component(name: &str) -> bool {
    // Narrow portable namespace: no alternate streams, DOS aliases (including
    // 8.3), Unicode folding ambiguities, device extensions or trimmed suffixes.
    if name.is_empty()
        || name.len() > 255
        || !name.is_ascii()
        || name.ends_with(['.', ' '])
        || name.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|', '~'])
        || name.bytes().any(|b| b.is_ascii_control())
    {
        return false;
    }
    let upper = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    !matches!(
        upper.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$" | "CLOCK$"
    ) && !(upper.len() == 4
        && upper.starts_with("COM")
        && upper.as_bytes()[3].is_ascii_digit())
        && !(upper.len() == 4
            && upper.starts_with("LPT")
            && upper.as_bytes()[3].is_ascii_digit())
}

pub(super) fn valid(path: &str) -> bool {
    policy::path(path) && path.len() < 240 && path.split('/').all(component)
}

pub(super) fn unique<'a>(paths: impl Iterator<Item = &'a String>) -> Result<()> {
    check(paths, true)
}

#[cfg(windows)]
pub(super) fn index_paths(paths: &[String]) -> Result<()> {
    check(paths.iter(), false)
}

fn check<'a>(paths: impl Iterator<Item = &'a String>, transferring: bool) -> Result<()> {
    let mut seen = BTreeMap::new();
    for path in paths {
        ensure!(
            if transferring {
                valid(path)
            } else {
                path.split('/')
                    .all(|p| component(p) && !p.eq_ignore_ascii_case(".git"))
            },
            "Unsupported Windows name"
        );
        for end in path.match_indices('/').map(|(i, _)| i).chain([path.len()]) {
            let part = &path[..end];
            let key = part.to_ascii_lowercase();
            let item = (part, end == path.len());
            ensure!(
                seen.insert(key, item).is_none_or(|old| old == item),
                "Case or file/directory collision"
            );
        }
    }
    Ok(())
}
