use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::DiscoveredGame;
use crate::filter;
use crate::path_norm::NormalizedPath;
use crate::registry::{self, Hive, RegView};
use crate::vdf;

/// Categories that explicitly mark an Epic Games manifest as a non-game item
/// (engine, editor, plugin, DLC, asset pack, etc.).
const ALWAYS_EXCLUDED_CATEGORIES: &[&str] = &[
    "engines", "plugins", "editors", "assets", "samples", "addons", "dlc", "mods",
];

/// Categories that mark non-game items when `"games"` is not also present.
const NON_GAME_ONLY_CATEGORIES: &[&str] = &["applications", "tools", "software", "launchers"];

/// Discover installed Epic Games titles from local `.item` manifests.
pub(crate) fn discover() -> (Vec<DiscoveredGame>, HashSet<NormalizedPath>) {
    let dirs = discover_manifest_dirs();
    discover_from_manifest_dirs(&dirs)
}

fn discover_manifest_dirs() -> Vec<PathBuf> {
    let mut candidates = Vec::new();

    for view in [RegView::Wow6432, RegView::Wow6464] {
        if let Some(data_path) = registry::read_string(
            Hive::LocalMachine,
            r"SOFTWARE\Epic Games\EpicGamesLauncher",
            "AppDataPath",
            view,
        ) {
            candidates.push(PathBuf::from(data_path).join("Manifests"));
        }
    }

    if let Some(data_path) = registry::read_string(
        Hive::CurrentUser,
        r"Software\Epic Games\EpicGamesLauncher",
        "AppDataPath",
        RegView::Default,
    ) {
        candidates.push(PathBuf::from(data_path).join("Manifests"));
    }

    if let Ok(program_data) = std::env::var("ProgramData") {
        candidates.push(
            PathBuf::from(program_data)
                .join("Epic")
                .join("EpicGamesLauncher")
                .join("Data")
                .join("Manifests"),
        );
    } else {
        candidates.push(PathBuf::from(
            r"C:\ProgramData\Epic\EpicGamesLauncher\Data\Manifests",
        ));
    }

    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for dir in candidates {
        if !dir.is_dir() {
            continue;
        }
        if let Some(norm) = NormalizedPath::from_path(&dir)
            && seen.insert(norm)
        {
            out.push(dir);
        }
    }
    out
}

/// Discover Epic games from one or more manifest directories containing `.item` JSON files.
pub(crate) fn discover_from_manifest_dirs(
    manifest_dirs: &[PathBuf],
) -> (Vec<DiscoveredGame>, HashSet<NormalizedPath>) {
    let mut games = Vec::new();
    let mut excluded_containers = HashSet::new();

    for dir in manifest_dirs {
        if let Some(norm) = NormalizedPath::from_path(dir) {
            excluded_containers.insert(norm);
        }

        let Ok(read_dir) = std::fs::read_dir(dir) else {
            continue;
        };

        for entry in read_dir.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
                continue;
            };
            if !ext.eq_ignore_ascii_case("item") {
                continue;
            }

            if let Some(game) = parse_item_manifest(&path) {
                games.push(game);
            }
        }
    }

    (games, excluded_containers)
}

fn parse_item_manifest(path: &Path) -> Option<DiscoveredGame> {
    let bytes = std::fs::read(path).ok()?;
    let text = vdf::decode_text(&bytes);
    let root: Value = serde_json::from_str(&text).ok()?;
    let obj = root.as_object()?;

    if obj.get("bIsIncompleteInstall").and_then(Value::as_bool) == Some(true) {
        return None;
    }

    if obj.get("bIsExecutable").and_then(Value::as_bool) == Some(false) {
        return None;
    }

    // Skip DLC / add-on manifests whose `AppName` differs from `MainGameAppName`.
    let app_name = obj
        .get("AppName")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let main_app_name = obj
        .get("MainGameAppName")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let (Some(app), Some(main_app)) = (app_name, main_app_name)
        && !app.eq_ignore_ascii_case(main_app)
    {
        return None;
    }

    if let Some(categories) = obj.get("AppCategories").and_then(Value::as_array) {
        let lower_cats: Vec<String> = categories
            .iter()
            .filter_map(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
            .collect();

        if lower_cats
            .iter()
            .any(|c| ALWAYS_EXCLUDED_CATEGORIES.contains(&c.as_str()))
        {
            return None;
        }

        let has_games = lower_cats.iter().any(|c| c == "games");
        if !has_games
            && lower_cats
                .iter()
                .any(|c| NON_GAME_ONLY_CATEGORIES.contains(&c.as_str()))
        {
            return None;
        }
    }

    let display_name = obj.get("DisplayName")?.as_str()?.trim();
    let install_location = obj.get("InstallLocation")?.as_str()?.trim();
    if display_name.is_empty() || install_location.is_empty() {
        return None;
    }

    let install_dir = PathBuf::from(install_location);
    let dir_name = install_dir.file_name().and_then(|n| n.to_str());
    if filter::is_excluded_app(display_name, dir_name) {
        return None;
    }

    if !install_dir.is_dir() {
        return None;
    }

    Some(DiscoveredGame {
        name: display_name.to_string(),
        install_dir,
    })
}
