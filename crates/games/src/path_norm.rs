use std::path::Path;

/// A normalized, case-folded Windows path split into a root prefix and path components.
///
/// Supports drive-letter paths (`C:\...`), forward slashes (`C:/...`),
/// Windows verbatim/device prefixes (`\\?\C:\...`, `\\.\C:\...`),
/// and UNC paths (`\\server\share\...`, `\\?\UNC\server\share\...`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct NormalizedPath {
    /// Lowercase root prefix: e.g. `"c:"` or `"\\\\server\\share"`.
    pub(crate) prefix: String,
    /// Lowercase path components after the root prefix.
    pub(crate) components: Vec<String>,
}

impl NormalizedPath {
    /// Normalize a filesystem `Path` without requiring it to exist on disk.
    ///
    /// Returns `None` for non-UTF-8 paths, relative paths without a Windows drive
    /// or UNC root, or paths that attempt `..` traversal above the root.
    pub(crate) fn from_path(path: &Path) -> Option<Self> {
        Self::parse(path.to_str()?)
    }

    /// Parse and normalize a path string.
    pub(crate) fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }

        // Handle Windows verbatim/device and UNC prefixes before splitting.
        let (prefix, remainder) = if let Some(rest) =
            strip_prefix_ignore_ascii_case(trimmed, r"\\?\UNC\")
                .or_else(|| strip_prefix_ignore_ascii_case(trimmed, "//?/UNC/"))
        {
            parse_unc_prefix(rest)?
        } else if let Some(rest) = trimmed
            .strip_prefix(r"\\?\")
            .or_else(|| trimmed.strip_prefix(r"\\.\"))
            .or_else(|| trimmed.strip_prefix("//?/"))
            .or_else(|| trimmed.strip_prefix("//./"))
        {
            parse_drive_prefix(rest)?
        } else if let Some(rest) = trimmed
            .strip_prefix(r"\\")
            .or_else(|| trimmed.strip_prefix("//"))
        {
            parse_unc_prefix(rest)?
        } else {
            parse_drive_prefix(trimmed)?
        };

        let mut components = Vec::new();
        for part in remainder.split(['\\', '/']) {
            if part.is_empty() || part == "." {
                continue;
            }
            if part == ".." {
                components.pop()?;
                continue;
            }
            components.push(part.to_lowercase());
        }

        Some(Self { prefix, components })
    }

    /// Returns the relative components of `file` strictly beneath `self`, if `self`
    /// is a component-wise ancestor directory of `file`.
    pub(crate) fn relative_file_components<'a>(
        &self,
        file: &'a NormalizedPath,
    ) -> Option<&'a [String]> {
        if self.prefix != file.prefix {
            return None;
        }
        if file.components.len() <= self.components.len() {
            return None;
        }
        if file.components[..self.components.len()] == self.components[..] {
            Some(&file.components[self.components.len()..])
        } else {
            None
        }
    }

    /// Returns `true` if this directory is too broad or generic to safely represent
    /// an individual game's installation root.
    pub(crate) fn is_broad_directory(&self) -> bool {
        let comps: Vec<&str> = self.components.iter().map(String::as_str).collect();
        let len = comps.len();

        // Drive or UNC share root (e.g. `C:\`, `\\server\share\`).
        if len == 0 {
            return true;
        }

        // System directories anywhere under these top-level roots are never valid game roots.
        if matches!(
            comps[0],
            "windows"
                | "programdata"
                | "$recycle.bin"
                | "system volume information"
                | "recovery"
                | "perflogs"
                | "boot"
                | "msocache"
        ) {
            return true;
        }

        // Never allow a path that ends on a generic container or store library folder.
        let last = comps[len - 1];
        if matches!(
            last,
            "program files"
                | "program files (x86)"
                | "programdata"
                | "steamapps"
                | "steamlibrary"
                | "epic games"
                | "gog games"
                | "gog galaxy"
                | "games"
                | "游戏"
                | "appdata"
                | "desktop"
                | "downloads"
                | "documents"
                | "temp"
                | "tmp"
        ) {
            return true;
        }

        // `...\steamapps\common` itself (never a single game).
        if len >= 2 && comps[len - 2] == "steamapps" && last == "common" {
            return true;
        }

        // Depth-1 generic or store roots (e.g. `C:\Program Files`, `D:\Games`, `D:\游戏`, `C:\Steam`).
        if len == 1 {
            return matches!(
                comps[0],
                "users"
                    | "program files"
                    | "program files (x86)"
                    | "games"
                    | "steam"
                    | "steamlibrary"
                    | "epic"
                    | "epic games"
                    | "gog"
                    | "gog games"
                    | "gog galaxy"
                    | "xboxgames"
                    | "riot games"
                    | "ubisoft"
                    | "ubisoft game launcher"
                    | "electronic arts"
                    | "ea games"
                    | "origin games"
                    | "blizzard"
                    | "battle.net"
                    | "temp"
                    | "tmp"
                    | "downloads"
                    | "desktop"
                    | "documents"
                    | "software"
                    | "apps"
                    | "applications"
                    | "tools"
                    | "游戏"
                    | "软件"
                    | "程序"
                    | "下载"
                    | "桌面"
            );
        }

        // Depth-2 checks.
        if len == 2 {
            // User profile directory (`C:\Users\<name>`).
            if comps[0] == "users" {
                return true;
            }
            // Top-level store / vendor folders inside Program Files.
            if matches!(comps[0], "program files" | "program files (x86)")
                && matches!(
                    comps[1],
                    "steam"
                        | "epic games"
                        | "epic"
                        | "gog galaxy"
                        | "gog.com"
                        | "gog games"
                        | "common files"
                        | "windowsapps"
                        | "modifiablewindowsapps"
                        | "valve"
                        | "ubisoft"
                        | "electronic arts"
                        | "ea games"
                        | "origin games"
                        | "riot games"
                        | "blizzard"
                        | "battle.net"
                        | "nvidia corporation"
                        | "amd"
                        | "intel"
                        | "microsoft"
                        | "windows nt"
                )
            {
                return true;
            }
            // Generic second-level library containers (e.g. `D:\MyFolder\Games`, `D:\游戏\Steam`).
            if matches!(
                comps[1],
                "games"
                    | "steam"
                    | "steamapps"
                    | "steamlibrary"
                    | "common"
                    | "epic games"
                    | "gog games"
                    | "gog galaxy"
                    | "xboxgames"
                    | "游戏"
            ) {
                return true;
            }
        }

        // Depth-3 checks.
        if len == 3 {
            // Standard user profile subdirectories (`C:\Users\<name>\Desktop`, `...\AppData`, etc.).
            if comps[0] == "users"
                && matches!(
                    comps[2],
                    "desktop"
                        | "documents"
                        | "downloads"
                        | "appdata"
                        | "onedrive"
                        | "saved games"
                        | "games"
                        | "videos"
                        | "pictures"
                        | "music"
                        | "favorites"
                        | "links"
                        | "contacts"
                        | "searches"
                        | "3d objects"
                )
            {
                return true;
            }

            // `C:\Program Files (x86)\GOG Galaxy\Games`
            if matches!(comps[0], "program files" | "program files (x86)")
                && comps[1] == "gog galaxy"
                && comps[2] == "games"
            {
                return true;
            }
        }

        // `C:\Users\<name>\AppData\Local|Roaming|LocalLow` (and `...\Local\Programs`).
        if comps[0] == "users" && len >= 4 && comps[2] == "appdata" {
            if len == 4 && matches!(comps[3], "local" | "roaming" | "locallow") {
                return true;
            }
            if len == 5
                && comps[3] == "local"
                && matches!(comps[4], "temp" | "programs" | "packages")
            {
                return true;
            }
        }

        false
    }
}

fn parse_drive_prefix(s: &str) -> Option<(String, &str)> {
    let bytes = s.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        // Require either exact `C:` or `C:\...` / `C:/...` (reject drive-relative `C:foo`).
        if bytes.len() > 2 && bytes[2] != b'\\' && bytes[2] != b'/' {
            return None;
        }
        let drive = format!("{}:", (bytes[0] as char).to_ascii_lowercase());
        let rest = s.get(2..).unwrap_or("");
        Some((drive, rest))
    } else {
        None
    }
}

fn parse_unc_prefix(s: &str) -> Option<(String, &str)> {
    let mut iter = s.split(['\\', '/']).filter(|part| !part.is_empty());
    let server = iter.next()?;
    let share = iter.next()?;
    let prefix = format!("\\\\{}\\{}", server.to_lowercase(), share.to_lowercase());

    // Find slice starting after `server` and `share`.
    let mut seen = 0usize;
    let mut idx = 0usize;
    let mut in_part = false;
    for (i, ch) in s.char_indices() {
        let is_sep = ch == '\\' || ch == '/';
        if !is_sep && !in_part {
            in_part = true;
            seen += 1;
            if seen == 3 {
                idx = i;
                break;
            }
        } else if is_sep && in_part {
            in_part = false;
        }
    }
    let rest = if seen >= 3 { &s[idx..] } else { "" };
    Some((prefix, rest))
}

fn strip_prefix_ignore_ascii_case<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() < prefix.len() || !s.is_char_boundary(prefix.len()) {
        return None;
    }
    let head = &s[..prefix.len()];
    if head.eq_ignore_ascii_case(prefix) {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

/// Returns `true` if `rel` is a safe relative directory name (no drive prefix, no `..` traversal).
pub(crate) fn is_safe_relative_subpath(rel: &str) -> bool {
    let trimmed = rel.trim();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed.starts_with(['\\', '/']) {
        return false;
    }
    if trimmed.as_bytes().get(1) == Some(&b':') {
        return false;
    }
    let mut has_component = false;
    for part in trimmed.split(['\\', '/']) {
        if part.is_empty() {
            continue;
        }
        if part == "." || part == ".." {
            return false;
        }
        has_component = true;
    }
    has_component
}
