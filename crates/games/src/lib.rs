//! Local, read-only Windows 11 game library discovery and executable identification.
//!
//! `qs-games` discovers locally installed games from Steam (registry + VDF library manifests +
//! `appmanifest_*.acf`), Epic Games (`.item` manifests), and GOG (`GOG.com\Games` registry keys)
//! without network access, subprocesses, or system modifications.
//!
//! Callers are expected to pair [`Library::identify`] with their own foreground-window check
//! (e.g. only querying the executable path of the active foreground window).

mod epic;
mod filter;
mod gog;
mod heuristic;
mod path_norm;
mod registry;
mod steam;
mod vdf;

#[cfg(test)]
mod tests;

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::path_norm::NormalizedPath;

#[derive(Debug, Clone)]
pub(crate) struct DiscoveredGame {
    pub(crate) name: String,
    pub(crate) install_dir: PathBuf,
}

#[derive(Debug, Clone)]
struct GameEntry {
    name: String,
    root: NormalizedPath,
    canonical_root: Option<NormalizedPath>,
}

/// An in-memory index of locally installed games for path-component-aware executable lookup.
#[derive(Debug, Clone, Default)]
pub struct Library {
    entries: Vec<GameEntry>,
}

impl Library {
    /// Discover installed games on the current Windows machine from Steam, Epic Games, and GOG.
    ///
    /// Performs only local read-only filesystem and Windows Registry queries. Missing stores,
    /// unreadable directories, or malformed manifests are skipped gracefully.
    pub fn discover() -> Self {
        let mut games = Vec::new();
        let mut excluded_containers = HashSet::new();

        let (steam_games, steam_containers) = steam::discover();
        games.extend(steam_games);
        excluded_containers.extend(steam_containers);

        let (epic_games, epic_containers) = epic::discover();
        games.extend(epic_games);
        excluded_containers.extend(epic_containers);

        games.extend(gog::discover());

        Self::from_discovered(games, &excluded_containers)
    }

    /// Identify the game corresponding to `exe`, returning its display name if matched.
    ///
    /// Matching is case-insensitive and strictly path-component-aware (preventing prefix
    /// collisions like `Game` matching `GameTwo`), selects the most specific install directory
    /// if directories nest, and rejects non-`.exe` paths, redistributables, launchers, crash
    /// handlers, anti-cheat bootstrappers, webview/browser helpers, utilities, and known
    /// desktop non-games. When a launcher manifest is unavailable, a second
    /// launcher-agnostic pass recognizes packaged Unity and Unreal game layouts.
    pub fn identify(&self, exe: &Path) -> Option<String> {
        let norm_exe = NormalizedPath::from_path(exe)?;
        if norm_exe.components.is_empty() {
            return None;
        }

        let mut best_match: Option<(&GameEntry, &[String], usize)> = None;

        for entry in &self.entries {
            if let Some(rel) = entry.root.relative_file_components(&norm_exe) {
                let depth = entry.root.components.len();
                if best_match.is_none_or(|(_, _, best_depth)| depth > best_depth) {
                    best_match = Some((entry, rel, depth));
                }
            }
            if let Some(canon) = &entry.canonical_root
                && let Some(rel) = canon.relative_file_components(&norm_exe)
            {
                let depth = canon.components.len();
                if best_match.is_none_or(|(_, _, best_depth)| depth > best_depth) {
                    best_match = Some((entry, rel, depth));
                }
            }
        }

        if let Some((entry, rel, _)) = best_match {
            if filter::is_excluded_executable(rel) {
                return None;
            }

            return Some(entry.name.clone());
        }

        heuristic::identify(exe)
    }

    /// Returns the number of unique installed games indexed in this library.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if no installed games were discovered.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub(crate) fn from_discovered(
        games: Vec<DiscoveredGame>,
        excluded_containers: &HashSet<NormalizedPath>,
    ) -> Self {
        let mut entries: Vec<GameEntry> = Vec::new();
        let mut seen_roots: HashSet<NormalizedPath> = HashSet::new();

        for game in games {
            let name = game.name.trim();
            if name.is_empty() {
                continue;
            }
            let Some(root) = NormalizedPath::from_path(&game.install_dir) else {
                continue;
            };
            if root.is_broad_directory() || excluded_containers.contains(&root) {
                continue;
            }

            let canonical_root = std::fs::canonicalize(&game.install_dir)
                .ok()
                .and_then(|p| NormalizedPath::from_path(&p))
                .filter(|canon| {
                    canon != &root
                        && !canon.is_broad_directory()
                        && !excluded_containers.contains(canon)
                });

            if seen_roots.contains(&root)
                || canonical_root
                    .as_ref()
                    .is_some_and(|canon| seen_roots.contains(canon))
            {
                continue;
            }

            seen_roots.insert(root.clone());
            if let Some(canon) = &canonical_root {
                seen_roots.insert(canon.clone());
            }

            entries.push(GameEntry {
                name: name.to_string(),
                root,
                canonical_root,
            });
        }

        entries.sort_by(|a, b| {
            let a_depth = a
                .canonical_root
                .as_ref()
                .map_or(a.root.components.len(), |c| {
                    a.root.components.len().max(c.components.len())
                });
            let b_depth = b
                .canonical_root
                .as_ref()
                .map_or(b.root.components.len(), |c| {
                    b.root.components.len().max(c.components.len())
                });
            b_depth.cmp(&a_depth).then_with(|| a.root.cmp(&b.root))
        });

        Self { entries }
    }
}
