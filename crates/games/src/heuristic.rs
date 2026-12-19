use std::path::{Path, PathBuf};

use crate::{filter, path_norm::NormalizedPath};

const MAX_ANCESTORS: usize = 8;
const MIN_GAME_ROOT_SCORE: u8 = 10;

/// Identify a game executable from the files that are shipped beside it.
///
/// This is intentionally launcher-agnostic. A launcher can move, rename, or omit
/// its registry records, while the runtime structure of a packaged Unity or Unreal
/// game must remain available for the game to start.
pub(crate) fn identify(exe: &Path) -> Option<String> {
    let norm_exe = NormalizedPath::from_path(exe)?;
    if norm_exe.components.is_empty() || !is_exe(exe) {
        return None;
    }

    let mut directory = exe.parent()?;
    for _ in 0..MAX_ANCESTORS {
        if let Some(score) = game_root_score(directory)
            && score >= MIN_GAME_ROOT_SCORE
            && let Some(root) = NormalizedPath::from_path(directory)
            && let Some(relative) = root.relative_file_components(&norm_exe)
            && !filter::is_excluded_executable(relative)
        {
            let name = display_name(directory, exe)?;
            if !filter::is_excluded_app(&name, directory.file_name().and_then(|n| n.to_str())) {
                return Some(name);
            }
        }

        directory = directory.parent()?;
    }

    None
}

/// Return the strongest known package signature for a possible game root.
///
/// The score is deliberately based on a combination of files and directories.
/// A single DLL or a generic `Content` directory is too common among desktop
/// applications to be useful on its own.
pub(crate) fn game_root_score(root: &Path) -> Option<u8> {
    if !root.is_dir() {
        return None;
    }

    let normalized = NormalizedPath::from_path(root)?;
    if normalized.is_broad_directory() && !is_named_generic_container(root) {
        return None;
    }

    let unity_player = root.join("UnityPlayer.dll").is_file();
    let game_assembly = root.join("GameAssembly.dll").is_file();
    let unity_data = has_direct_child_ending_with(root, "_Data");
    if unity_data && (unity_player || game_assembly) {
        // UnityPlayer.dll + *_Data is the normal player layout. IL2CPP builds
        // also carry GameAssembly.dll, so give that combination extra weight.
        return Some(if unity_player && game_assembly {
            12
        } else {
            10
        });
    }

    if has_unreal_package(root) {
        return Some(10);
    }

    None
}

fn has_unreal_package(root: &Path) -> bool {
    let candidates = std::iter::once(root.to_path_buf()).chain(direct_child_dirs(root));

    candidates.into_iter().any(|component| {
        component.join("Binaries").join("Win64").is_dir()
            && has_pak_file(&component.join("Content").join("Paks"))
    })
}

fn has_pak_file(directory: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return false;
    };

    entries.flatten().any(|entry| {
        entry.file_type().is_ok_and(|kind| kind.is_file())
            && entry
                .path()
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("pak"))
    })
}

fn has_direct_child_ending_with(directory: &Path, suffix: &str) -> bool {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return false;
    };

    entries.flatten().any(|entry| {
        entry.file_type().is_ok_and(|kind| kind.is_dir())
            && entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.to_lowercase().ends_with(&suffix.to_lowercase()))
    })
}

fn direct_child_dirs(directory: &Path) -> impl Iterator<Item = PathBuf> {
    std::fs::read_dir(directory)
        .ok()
        .into_iter()
        .flat_map(|entries| entries.flatten())
        .filter_map(|entry| {
            entry
                .file_type()
                .ok()
                .filter(|kind| kind.is_dir())
                .map(|_| entry.path())
        })
}

fn is_exe(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
}

fn display_name(root: &Path, exe: &Path) -> Option<String> {
    let root_name = root.file_name().and_then(|name| name.to_str());
    if let Some(name) = root_name.and_then(clean_directory_name)
        && !is_generic_directory_name(name)
    {
        return Some(name.to_string());
    }

    // Some launchers keep the actual Unity player under a generic `Games` or
    // `Client` directory. Walk up a small distance to find a useful parent name.
    let mut parent = root.parent();
    for _ in 0..3 {
        let Some(candidate) = parent else {
            break;
        };
        if let Some(name) = candidate
            .file_name()
            .and_then(|value| value.to_str())
            .and_then(clean_directory_name)
            && !is_generic_directory_name(name)
        {
            return Some(name.to_string());
        }
        parent = candidate.parent();
    }

    exe.file_stem()
        .and_then(|stem| stem.to_str())
        .and_then(clean_executable_name)
        .map(str::to_string)
}

fn clean_directory_name(name: &str) -> Option<&str> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return None;
    }

    let lower = trimmed.to_lowercase();
    for suffix in [" game", " games", " client"] {
        if lower.ends_with(suffix) {
            let end = trimmed.len().saturating_sub(suffix.len());
            let result = trimmed[..end].trim();
            return (!result.is_empty()).then_some(result);
        }
    }

    Some(trimmed)
}

fn clean_executable_name(name: &str) -> Option<&str> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return None;
    }

    let lower = trimmed.to_lowercase();
    for suffix in [
        "-win64-shipping",
        "_win64_shipping",
        "-windowsnoeditor",
        "_windowsnoeditor",
        "-shipping",
        "_shipping",
        "-client",
        "_client",
    ] {
        if lower.ends_with(suffix) {
            let end = trimmed.len().saturating_sub(suffix.len());
            let result = trimmed[..end].trim();
            return (!result.is_empty()).then_some(result);
        }
    }

    Some(trimmed)
}

fn is_generic_directory_name(name: &str) -> bool {
    matches!(
        name.to_lowercase().as_str(),
        "game"
            | "games"
            | "client"
            | "bin"
            | "binaries"
            | "win64"
            | "engine"
            | "content"
            | "launcher"
            | "launchers"
            | "program files"
            | "program files (x86)"
            | "software"
            | "apps"
    )
}

fn is_named_generic_container(path: &Path) -> bool {
    let Some(name) = path
        .file_name()
        .and_then(|value| value.to_str())
        .and_then(clean_directory_name)
    else {
        return false;
    };
    if !is_generic_directory_name(name) {
        return false;
    }

    path.parent()
        .and_then(|parent| parent.file_name())
        .and_then(|value| value.to_str())
        .and_then(clean_directory_name)
        .is_some_and(|parent| !is_generic_directory_name(parent))
}
