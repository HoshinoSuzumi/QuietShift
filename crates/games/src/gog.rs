use std::path::PathBuf;

use crate::DiscoveredGame;
use crate::filter;
use crate::registry::{self, Hive, RegView};

/// A raw GOG registry game entry before filtering and path validation.
#[derive(Debug, Clone)]
pub(crate) struct GogRecord {
    pub(crate) name: String,
    pub(crate) path: String,
    pub(crate) depends_on: Option<String>,
}

/// Discover installed GOG games from local read-only Windows Registry keys.
pub(crate) fn discover() -> Vec<DiscoveredGame> {
    let records = read_registry_records();
    discover_from_records(&records)
}

fn read_registry_records() -> Vec<GogRecord> {
    let sources = [
        (
            Hive::LocalMachine,
            r"SOFTWARE\GOG.com\Games",
            RegView::Wow6432,
        ),
        (
            Hive::LocalMachine,
            r"SOFTWARE\GOG.com\Games",
            RegView::Wow6464,
        ),
        (
            Hive::CurrentUser,
            r"Software\GOG.com\Games",
            RegView::Default,
        ),
    ];

    let mut records = Vec::new();
    for (hive, base_key, view) in sources {
        for subkey in registry::list_subkeys(hive, base_key, view) {
            let full_key = format!(r"{base_key}\{subkey}");
            let name = registry::read_string(hive, &full_key, "gameName", view)
                .or_else(|| registry::read_string(hive, &full_key, "GAMENAME", view));
            let path = registry::read_string(hive, &full_key, "path", view)
                .or_else(|| registry::read_string(hive, &full_key, "PATH", view));
            let depends_on = registry::read_string(hive, &full_key, "dependsOn", view)
                .or_else(|| registry::read_string(hive, &full_key, "DEPENDSON", view));

            if let (Some(name), Some(path)) = (name, path) {
                records.push(GogRecord {
                    name,
                    path,
                    depends_on,
                });
            }
        }
    }

    records
}

/// Filter and validate GOG game records into discovered game entries.
pub(crate) fn discover_from_records(records: &[GogRecord]) -> Vec<DiscoveredGame> {
    let mut games = Vec::new();

    for rec in records {
        // Skip DLC / expansion entries that depend on a base game.
        if let Some(dep) = rec.depends_on.as_deref()
            && !dep.trim().is_empty()
        {
            continue;
        }

        let name = rec.name.trim();
        let path_str = rec.path.trim();
        if name.is_empty() || path_str.is_empty() {
            continue;
        }

        let install_dir = PathBuf::from(path_str);
        let dir_name = install_dir.file_name().and_then(|n| n.to_str());
        if filter::is_excluded_app(name, dir_name) {
            continue;
        }

        if !install_dir.is_dir() {
            continue;
        }

        games.push(DiscoveredGame {
            name: name.to_string(),
            install_dir,
        });
    }

    games
}
