use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::DiscoveredGame;
use crate::filter;
use crate::path_norm::{self, NormalizedPath};
use crate::registry::{self, Hive, RegView};
use crate::vdf;

/// Discover installed Steam games from local registry keys, VDF library manifests,
/// and `appmanifest_*.acf` files.
pub(crate) fn discover() -> (Vec<DiscoveredGame>, HashSet<NormalizedPath>) {
    let roots = discover_steam_roots();
    discover_from_steam_roots(&roots)
}

/// Locate candidate Steam installation directories from Windows Registry and common fallbacks.
fn discover_steam_roots() -> Vec<PathBuf> {
    let mut candidates = Vec::new();

    if let Some(p) = registry::read_string(
        Hive::CurrentUser,
        r"Software\Valve\Steam",
        "SteamPath",
        RegView::Default,
    ) {
        candidates.push(PathBuf::from(p));
    }

    if let Some(exe) = registry::read_string(
        Hive::CurrentUser,
        r"Software\Valve\Steam",
        "SteamExe",
        RegView::Default,
    ) && let Some(parent) = Path::new(&exe).parent()
    {
        candidates.push(parent.to_path_buf());
    }

    for view in [RegView::Wow6432, RegView::Wow6464] {
        if let Some(p) = registry::read_string(
            Hive::LocalMachine,
            r"SOFTWARE\Valve\Steam",
            "InstallPath",
            view,
        ) {
            candidates.push(PathBuf::from(p));
        }
    }

    if let Ok(pf86) = std::env::var("ProgramFiles(x86)") {
        candidates.push(PathBuf::from(pf86).join("Steam"));
    }
    if let Ok(pf) = std::env::var("ProgramFiles") {
        candidates.push(PathBuf::from(pf).join("Steam"));
    }
    candidates.push(PathBuf::from(r"C:\Steam"));

    dedupe_existing_dirs(candidates)
}

/// Discover Steam games and container directories starting from one or more Steam roots.
pub(crate) fn discover_from_steam_roots(
    steam_roots: &[PathBuf],
) -> (Vec<DiscoveredGame>, HashSet<NormalizedPath>) {
    let mut library_candidates = Vec::new();
    let mut excluded_containers = HashSet::new();

    for root in steam_roots {
        if let Some(norm) = NormalizedPath::from_path(root) {
            excluded_containers.insert(norm);
        }
        library_candidates.push(root.clone());

        for vdf_rel in [
            Path::new("steamapps").join("libraryfolders.vdf"),
            Path::new("config").join("libraryfolders.vdf"),
        ] {
            let vdf_path = root.join(vdf_rel);
            if vdf_path.is_file() {
                for lib_path in parse_library_folders_vdf(&vdf_path) {
                    library_candidates.push(lib_path);
                }
            }
        }
    }

    let library_dirs = dedupe_existing_dirs(library_candidates);
    let mut games = Vec::new();

    for lib_dir in &library_dirs {
        if let Some(norm) = NormalizedPath::from_path(lib_dir) {
            excluded_containers.insert(norm);
        }
        let steamapps = lib_dir.join("steamapps");
        if let Some(norm) = NormalizedPath::from_path(&steamapps) {
            excluded_containers.insert(norm);
        }
        let common = steamapps.join("common");
        if let Some(norm) = NormalizedPath::from_path(&common) {
            excluded_containers.insert(norm);
        }

        if !steamapps.is_dir() {
            continue;
        }

        let Ok(read_dir) = std::fs::read_dir(&steamapps) else {
            continue;
        };

        for entry in read_dir.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let lower = file_name.to_ascii_lowercase();
            if !lower.starts_with("appmanifest_") || !lower.ends_with(".acf") {
                continue;
            }

            if let Some(game) = parse_app_manifest(&path, &common) {
                games.push(game);
            }
        }
    }

    (games, excluded_containers)
}

/// Extract library folder paths from a Steam `libraryfolders.vdf` file.
/// Supports both the modern nested-object format (`"0" { "path" "..." }`) and
/// the legacy flat format (`"1" "D:\\SteamLibrary"`).
pub(crate) fn parse_library_folders_vdf(path: &Path) -> Vec<PathBuf> {
    let Some(doc) = vdf::parse_file(path) else {
        return Vec::new();
    };
    let Some(folders) = doc.get("libraryfolders").and_then(|v| v.as_table()) else {
        return Vec::new();
    };

    let mut out = Vec::new();
    for (key, value) in folders {
        if let Some(table) = value.as_table() {
            if let Some((_, path_val)) = table.iter().find(|(k, _)| k.eq_ignore_ascii_case("path"))
                && let Some(s) = path_val.as_str()
            {
                let trimmed = s.trim();
                if !trimmed.is_empty() {
                    out.push(PathBuf::from(trimmed));
                }
            }
        } else if key.chars().all(|c| c.is_ascii_digit())
            && let Some(s) = value.as_str()
        {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                out.push(PathBuf::from(trimmed));
            }
        }
    }
    out
}

/// Parse a single Steam `appmanifest_<appid>.acf` file and validate the resulting game entry.
fn parse_app_manifest(manifest_path: &Path, common_dir: &Path) -> Option<DiscoveredGame> {
    let doc = vdf::parse_file(manifest_path)?;
    let state = doc.get("AppState")?;

    if let Some(appid_str) = state.get("appid").and_then(|v| v.as_str())
        && let Ok(appid) = appid_str.trim().parse::<u64>()
        && filter::is_excluded_steam_appid(appid)
    {
        return None;
    }

    let name = state.get("name")?.as_str()?.trim();
    let install_dir_name = state.get("installdir")?.as_str()?.trim();

    if name.is_empty() || !path_norm::is_safe_relative_subpath(install_dir_name) {
        return None;
    }

    if filter::is_excluded_app(name, Some(install_dir_name)) {
        return None;
    }

    let install_dir = common_dir.join(install_dir_name);
    if !install_dir.is_dir() {
        return None;
    }

    Some(DiscoveredGame {
        name: name.to_string(),
        install_dir,
    })
}

fn dedupe_existing_dirs(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for path in paths {
        if !path.is_dir() {
            continue;
        }
        if let Some(norm) = NormalizedPath::from_path(&path)
            && seen.insert(norm)
        {
            out.push(path);
        }
    }
    out
}
