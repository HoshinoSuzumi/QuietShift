use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::gog::GogRecord;
use crate::path_norm::NormalizedPath;
use crate::{DiscoveredGame, Library, epic, gog, heuristic, steam, vdf};

static NEXT_FIXTURE_ID: AtomicU64 = AtomicU64::new(1);

struct TempFixture {
    root: PathBuf,
}

impl TempFixture {
    fn new(tag: &str) -> Self {
        let id = NEXT_FIXTURE_ID.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let root = std::env::temp_dir().join(format!("qs-games-{tag}-{pid}-{id}"));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("create temp fixture root");
        Self { root }
    }

    fn mkdir(&self, rel: impl AsRef<Path>) -> PathBuf {
        let full = self.root.join(rel);
        fs::create_dir_all(&full).expect("create fixture dir");
        full
    }

    fn write_bytes(&self, rel: impl AsRef<Path>, data: &[u8]) -> PathBuf {
        let full = self.root.join(rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).expect("create parent dir");
        }
        fs::write(&full, data).expect("write fixture file");
        full
    }

    fn write_text(&self, rel: impl AsRef<Path>, text: &str) -> PathBuf {
        self.write_bytes(rel, text.as_bytes())
    }
}

impl Drop for TempFixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn escape_vdf_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', r"\\")
}

#[test]
fn steam_discovery_with_chinese_paths_and_filters() {
    let fx = TempFixture::new("steam");

    let steam_root = fx.mkdir("Steam");
    let cn_lib = fx.mkdir(r"我的游戏\SteamLibrary");
    let legacy_lib = fx.mkdir("LegacyLib");

    // Primary game in Steam root.
    let hades_dir = fx.mkdir(r"Steam\steamapps\common\Hades");
    // Chinese game in Chinese library path.
    let wukong_dir = fx.mkdir(r"我的游戏\SteamLibrary\steamapps\common\黑神话悟空");
    // Legacy library game.
    let observer_dir = fx.mkdir(r"LegacyLib\steamapps\common\Observer");
    // Non-games that must be rejected.
    let _wallpaper_dir = fx.mkdir(r"Steam\steamapps\common\wallpaper_engine");
    let _redist_dir = fx.mkdir(r"Steam\steamapps\common\Steamworks Shared");
    let _server_dir = fx.mkdir(r"Steam\steamapps\common\Valheim dedicated server");
    let _ost_dir = fx.mkdir(r"Steam\steamapps\common\Hades OST");

    // Modern libraryfolders.vdf with UTF-8 BOM and escaped Chinese path.
    let modern_vdf = format!(
        "\u{FEFF}\"libraryfolders\"\n{{\n\t\"0\"\n\t{{\n\t\t\"path\"\t\t\"{}\"\n\t}}\n\t\"1\"\n\t{{\n\t\t\"path\"\t\t\"{}\"\n\t}}\n}}\n",
        escape_vdf_path(&steam_root),
        escape_vdf_path(&cn_lib),
    );
    fx.write_text(r"Steam\steamapps\libraryfolders.vdf", &modern_vdf);

    // Legacy format in config/libraryfolders.vdf pointing to LegacyLib.
    let legacy_vdf = format!(
        "\"LibraryFolders\"\n{{\n\t\"TimeNextStatsReport\"\t\"123456\"\n\t\"1\"\t\"{}\"\n}}\n",
        escape_vdf_path(&legacy_lib),
    );
    fx.write_text(r"Steam\config\libraryfolders.vdf", &legacy_vdf);

    // Valid games.
    fx.write_text(
        r"Steam\steamapps\appmanifest_1145360.acf",
        r#""AppState" { "appid" "1145360" "name" "Hades" "installdir" "Hades" }"#,
    );
    fx.write_text(
        r"我的游戏\SteamLibrary\steamapps\appmanifest_2358720.acf",
        r#""AppState" { "appid" "2358720" "name" "黑神话：悟空" "installdir" "黑神话悟空" }"#,
    );
    fx.write_text(
        r"LegacyLib\steamapps\appmanifest_514900.acf",
        r#""AppState" { "appid" "514900" "name" "Observer: System Redux" "installdir" "Observer" }"#,
    );

    // Excluded non-games & invalid manifests.
    fx.write_text(
        r"Steam\steamapps\appmanifest_431960.acf",
        r#""AppState" { "appid" "431960" "name" "Wallpaper Engine" "installdir" "wallpaper_engine" }"#,
    );
    fx.write_text(
        r"Steam\steamapps\appmanifest_228980.acf",
        r#""AppState" { "appid" "228980" "name" "Steamworks Common Redistributables" "installdir" "Steamworks Shared" }"#,
    );
    fx.write_text(
        r"Steam\steamapps\appmanifest_896660.acf",
        r#""AppState" { "appid" "896660" "name" "Valheim Dedicated Server" "installdir" "Valheim dedicated server" }"#,
    );
    fx.write_text(
        r"Steam\steamapps\appmanifest_1145361.acf",
        r#""AppState" { "appid" "1145361" "name" "Hades Original Soundtrack" "installdir" "Hades OST" }"#,
    );
    fx.write_text(
        r"Steam\steamapps\appmanifest_999999.acf",
        r#""AppState" { "appid" "999999" "name" "Traversal Attempt" "installdir" ".." }"#,
    );
    fx.write_text(
        r"Steam\steamapps\appmanifest_888888.acf",
        r#""AppState" { "appid" "888888" "name" "Ghost Game" "installdir" "DoesNotExist" }"#,
    );

    let (games, containers) = steam::discover_from_steam_roots(std::slice::from_ref(&steam_root));
    let lib = Library::from_discovered(games, &containers);

    assert_eq!(lib.len(), 3);
    assert!(!lib.is_empty());

    // Exact, case-insensitive, forward-slash, and verbatim `\\?\` matches.
    assert_eq!(
        lib.identify(&hades_dir.join(r"x64\Hades.exe")),
        Some("Hades".to_string())
    );
    let forward_hades = hades_dir
        .join(r"X64\hades.EXE")
        .to_string_lossy()
        .replace('\\', "/");
    assert_eq!(
        lib.identify(Path::new(&forward_hades)),
        Some("Hades".to_string())
    );
    let verbatim_wukong = format!(
        r"\\?\{}",
        wukong_dir
            .join(r"b1\Binaries\Win64\b1-Win64-Shipping.exe")
            .display()
    );
    assert_eq!(
        lib.identify(Path::new(&verbatim_wukong)),
        Some("黑神话：悟空".to_string())
    );
    // Ensure `Observer.exe` is NOT falsely rejected as a server.
    assert_eq!(
        lib.identify(&observer_dir.join("Observer.exe")),
        Some("Observer: System Redux".to_string())
    );

    // Non-game apps rejected at discovery time.
    assert_eq!(
        lib.identify(&steam_root.join(r"steamapps\common\wallpaper_engine\wallpaper64.exe")),
        None
    );
    assert_eq!(
        lib.identify(
            &steam_root.join(
                r"steamapps\common\Steamworks Shared\_CommonRedist\vcredist\VC_redist.x64.exe"
            )
        ),
        None
    );

    // Redistributables, launchers, crash handlers, anti-cheat, web helpers, utilities rejected.
    let rejected_exes = [
        r"_CommonRedist\DirectX\Jun2010\DXSETUP.exe",
        r"_CommonRedist\vcredist\2019\VC_redist.x64.exe",
        r"UnityCrashHandler64.exe",
        r"Engine\Binaries\Win64\CrashReportClient.exe",
        r"Engine\Binaries\Win64\UnrealCEFSubProcess.exe",
        r"HadesLauncher.exe",
        r"Launcher\LariLauncher.exe",
        r"EasyAntiCheat\EasyAntiCheat_EOS_Setup.exe",
        r"start_protected_game.exe",
        r"unins000.exe",
        r"ConfigTool.exe",
        r"x64\Hades.dll",
        r"x64\GameHelper64.exe",
        r"BattlEye\BEService_x64.exe",
    ];
    for rel in rejected_exes {
        assert_eq!(
            lib.identify(&hades_dir.join(rel)),
            None,
            "expected {rel} to be rejected"
        );
    }
}

#[test]
fn epic_discovery_filters_engines_dlcs_and_incomplete() {
    let fx = TempFixture::new("epic");
    let manifests_dir = fx.mkdir("Manifests");
    let cp_dir = fx.mkdir(r"EpicGames\Cyberpunk2077");
    let cn_game_dir = fx.mkdir(r"Epic库\鸣潮");
    let ue_dir = fx.mkdir(r"EpicGames\UE_5.4");
    let twin_dir = fx.mkdir(r"EpicGames\Twinmotion");
    let inc_dir = fx.mkdir(r"EpicGames\HalfInstalled");

    // Valid Epic game.
    fx.write_text(
        r"Manifests\cyberpunk.item",
        &serde_json::json!({
            "bIsIncompleteInstall": false,
            "bIsExecutable": true,
            "AppCategories": ["public", "games"],
            "DisplayName": "Cyberpunk 2077",
            "InstallLocation": cp_dir.to_string_lossy(),
            "AppName": "Ginger",
            "MainGameAppName": "Ginger"
        })
        .to_string(),
    );

    // Valid Epic game in Chinese path (with UTF-8 BOM).
    let cn_json = serde_json::json!({
        "bIsIncompleteInstall": false,
        "AppCategories": ["public", "games"],
        "DisplayName": "鸣潮",
        "InstallLocation": cn_game_dir.to_string_lossy(),
        "AppName": "WutheringWaves",
        "MainGameAppName": "WutheringWaves"
    })
    .to_string();
    fx.write_text(r"Manifests\wuthering.item", &format!("\u{FEFF}{cn_json}"));

    // DLC manifest (AppName != MainGameAppName) -> rejected.
    fx.write_text(
        r"Manifests\cyberpunk_dlc.item",
        &serde_json::json!({
            "bIsIncompleteInstall": false,
            "AppCategories": ["public", "games"],
            "DisplayName": "Cyberpunk 2077: Phantom Liberty",
            "InstallLocation": cp_dir.to_string_lossy(),
            "AppName": "GingerDLC",
            "MainGameAppName": "Ginger"
        })
        .to_string(),
    );

    // Unreal Engine -> rejected via category.
    fx.write_text(
        r"Manifests\ue5.item",
        &serde_json::json!({
            "bIsIncompleteInstall": false,
            "AppCategories": ["public", "engines"],
            "DisplayName": "Unreal Engine 5.4",
            "InstallLocation": ue_dir.to_string_lossy()
        })
        .to_string(),
    );

    // Non-game application -> rejected via category & name.
    fx.write_text(
        r"Manifests\twinmotion.item",
        &serde_json::json!({
            "bIsIncompleteInstall": false,
            "AppCategories": ["public", "applications"],
            "DisplayName": "Twinmotion",
            "InstallLocation": twin_dir.to_string_lossy()
        })
        .to_string(),
    );

    // Incomplete install -> rejected.
    fx.write_text(
        r"Manifests\incomplete.item",
        &serde_json::json!({
            "bIsIncompleteInstall": true,
            "AppCategories": ["public", "games"],
            "DisplayName": "Half Installed",
            "InstallLocation": inc_dir.to_string_lossy()
        })
        .to_string(),
    );

    // Non-executable item -> rejected.
    fx.write_text(
        r"Manifests\non_exec.item",
        &serde_json::json!({
            "bIsIncompleteInstall": false,
            "bIsExecutable": false,
            "AppCategories": ["public", "games"],
            "DisplayName": "Bonus Pack",
            "InstallLocation": inc_dir.to_string_lossy()
        })
        .to_string(),
    );

    // Broad directory -> rejected.
    fx.write_text(
        r"Manifests\broad.item",
        &serde_json::json!({
            "bIsIncompleteInstall": false,
            "AppCategories": ["public", "games"],
            "DisplayName": "Bogus Broad Game",
            "InstallLocation": r"C:\Program Files\Epic Games"
        })
        .to_string(),
    );

    let (games, containers) = epic::discover_from_manifest_dirs(&[manifests_dir]);
    let lib = Library::from_discovered(games, &containers);

    assert_eq!(lib.len(), 2);
    assert_eq!(
        lib.identify(&cp_dir.join(r"bin\x64\Cyberpunk2077.exe")),
        Some("Cyberpunk 2077".to_string())
    );
    assert_eq!(lib.identify(&cp_dir.join("REDprelauncher.exe")), None);
    assert_eq!(
        lib.identify(&cn_game_dir.join(r"Client\Binaries\Win64\Client-Win64-Shipping.exe")),
        Some("鸣潮".to_string())
    );
    assert_eq!(
        lib.identify(&ue_dir.join(r"Engine\Binaries\Win64\UnrealEditor.exe")),
        None
    );
}

#[test]
fn gog_discovery_and_dlc_filtering() {
    let fx = TempFixture::new("gog");
    let witcher_dir = fx.mkdir(r"GogLib\The Witcher 3");
    let galaxy_dir = fx.mkdir(r"GogLib\GOG Galaxy");

    let records = vec![
        GogRecord {
            name: "The Witcher 3: Wild Hunt".to_string(),
            path: witcher_dir.to_string_lossy().into_owned(),
            depends_on: Some(String::new()),
        },
        GogRecord {
            name: "Hearts of Stone".to_string(),
            path: witcher_dir.to_string_lossy().into_owned(),
            depends_on: Some("1207658924".to_string()),
        },
        GogRecord {
            name: "GOG Galaxy".to_string(),
            path: galaxy_dir.to_string_lossy().into_owned(),
            depends_on: None,
        },
        GogRecord {
            name: "Missing Path Game".to_string(),
            path: fx.root.join("NoSuchDir").to_string_lossy().into_owned(),
            depends_on: None,
        },
    ];

    let games = gog::discover_from_records(&records);
    let lib = Library::from_discovered(games, &HashSet::new());

    assert_eq!(lib.len(), 1);
    assert_eq!(
        lib.identify(&witcher_dir.join(r"bin\x64_dx12\witcher3.exe")),
        Some("The Witcher 3: Wild Hunt".to_string())
    );
    assert_eq!(lib.identify(&witcher_dir.join("REDprelauncher.exe")), None);
    assert_eq!(lib.identify(&witcher_dir.join("unins000.exe")), None);
}

#[test]
fn path_component_prefix_collision_and_nested_longest_match() {
    let fx = TempFixture::new("prefix");
    let halo_dir = fx.mkdir(r"Store\Halo");
    let halo_infinite_dir = fx.mkdir(r"Store\HaloInfinite");
    let bundle_dir = fx.mkdir(r"Store\Bundle");
    let nested_dir = fx.mkdir(r"Store\Bundle\StandaloneExpansion");

    let games = vec![
        DiscoveredGame {
            name: "Halo".to_string(),
            install_dir: halo_dir.clone(),
        },
        DiscoveredGame {
            name: "Bundle Base".to_string(),
            install_dir: bundle_dir.clone(),
        },
        DiscoveredGame {
            name: "Standalone Expansion".to_string(),
            install_dir: nested_dir.clone(),
        },
    ];
    let lib = Library::from_discovered(games, &HashSet::new());

    assert_eq!(lib.len(), 3);

    // Component-aware matching must NOT match `HaloInfinite` against `Halo`.
    assert_eq!(
        lib.identify(&halo_infinite_dir.join("HaloInfinite.exe")),
        None
    );
    assert_eq!(
        lib.identify(&halo_dir.join("Halo.exe")),
        Some("Halo".to_string())
    );
    // The directory itself is not an executable inside the directory.
    assert_eq!(lib.identify(&halo_dir), None);

    // Nested game directory prefers the more specific root.
    assert_eq!(
        lib.identify(&nested_dir.join("Expansion.exe")),
        Some("Standalone Expansion".to_string())
    );
    assert_eq!(
        lib.identify(&bundle_dir.join("BaseGame.exe")),
        Some("Bundle Base".to_string())
    );

    // Lexical `..` escaping out of a game directory must not match.
    assert_eq!(
        lib.identify(&halo_dir.join(r"..\HaloInfinite\HaloInfinite.exe")),
        None
    );
}

#[test]
fn broad_directory_rejection_rules() {
    let broad_paths = [
        r"C:\",
        r"D:\",
        r"C:\Windows",
        r"C:\Windows\System32",
        r"C:\ProgramData",
        r"C:\ProgramData\Epic",
        r"C:\Program Files",
        r"C:\Program Files (x86)",
        r"C:\Program Files (x86)\Steam",
        r"C:\Program Files\Epic Games",
        r"C:\Program Files (x86)\GOG Galaxy",
        r"C:\Program Files (x86)\GOG Galaxy\Games",
        r"C:\Users",
        r"C:\Users\timothy",
        r"C:\Users\timothy\Desktop",
        r"C:\Users\timothy\Downloads",
        r"C:\Users\timothy\Documents",
        r"C:\Users\timothy\AppData",
        r"C:\Users\timothy\AppData\Local",
        r"C:\Users\timothy\AppData\Roaming",
        r"C:\Users\timothy\AppData\Local\Temp",
        r"D:\Games",
        r"D:\游戏",
        r"D:\SteamLibrary",
        r"D:\SteamLibrary\steamapps",
        r"D:\SteamLibrary\steamapps\common",
        r"D:\我的游戏\SteamLibrary\steamapps\common",
        r"C:\GOG Games",
    ];
    for p in broad_paths {
        let norm = NormalizedPath::parse(p).expect("parse path");
        assert!(
            norm.is_broad_directory(),
            "expected {p} to be rejected as broad"
        );
    }

    let valid_game_roots = [
        r"C:\Program Files\Epic Games\Fortnite",
        r"C:\GOG Games\Witcher 3",
        r"D:\Games\Elden Ring",
        r"D:\我的游戏\SteamLibrary\steamapps\common\黑神话悟空",
        r"C:\Program Files (x86)\GOG Galaxy\Games\Cyberpunk 2077",
    ];
    for p in valid_game_roots {
        let norm = NormalizedPath::parse(p).expect("parse path");
        assert!(
            !norm.is_broad_directory(),
            "expected {p} to be accepted as a game root"
        );
    }
}

#[test]
fn vdf_parser_handles_escapes_comments_bom_and_unicode() {
    let sample = "\u{FEFF}// Steam library manifest\n\"LibraryFolders\" {\n\t\"0\" {\n\t\t\"path\" \"D:\\\\我的游戏\\\\Steam \\\"Main\\\"\"\n\t}\n}";
    let doc = vdf::parse(sample).expect("parse VDF");
    let path = doc
        .get("libraryfolders")
        .and_then(|v| v.get("0"))
        .and_then(|v| v.get("PATH"))
        .and_then(|v| v.as_str());
    assert_eq!(path, Some("D:\\我的游戏\\Steam \"Main\""));

    // UTF-16 LE BOM decoding.
    let utf16_text = "\"AppState\" { \"name\" \"仙剑奇侠传\" }";
    let mut bytes = vec![0xFF, 0xFE];
    for unit in utf16_text.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    let decoded = vdf::decode_text(&bytes);
    let doc2 = vdf::parse(&decoded).expect("parse UTF-16LE decoded VDF");
    assert_eq!(
        doc2.get("appstate")
            .and_then(|v| v.get("name"))
            .and_then(|v| v.as_str()),
        Some("仙剑奇侠传")
    );
}

#[test]
fn deduplication_and_discover_smoke() {
    let fx = TempFixture::new("dedupe");
    let game_dir = fx.mkdir(r"Store\HollowKnight");
    let alt_slashes = PathBuf::from(game_dir.to_string_lossy().replace('\\', "/"));

    let games = vec![
        DiscoveredGame {
            name: "Hollow Knight".to_string(),
            install_dir: game_dir.clone(),
        },
        DiscoveredGame {
            name: "Hollow Knight".to_string(),
            install_dir: alt_slashes,
        },
    ];

    let lib = Library::from_discovered(games, &HashSet::new());
    assert_eq!(lib.len(), 1);
    assert_eq!(
        lib.identify(&game_dir.join("hollow_knight.exe")),
        Some("Hollow Knight".to_string())
    );

    // Smoke test local read-only discovery (must never panic regardless of host installs).
    let live = Library::discover();
    let count = live.len();
    assert_eq!(live.is_empty(), count == 0);
}

#[test]
fn launcher_agnostic_engine_signatures_identify_unregistered_games() {
    let fx = TempFixture::new("heuristic");

    let genshin_dir = fx.mkdir(r"HoYoPlay/games/Genshin Impact game");
    fx.write_bytes(
        r"HoYoPlay/games/Genshin Impact game/UnityPlayer.dll",
        b"unity",
    );
    fx.write_bytes(
        r"HoYoPlay/games/Genshin Impact game/GameAssembly.dll",
        b"il2cpp",
    );
    fx.mkdir(r"HoYoPlay/games/Genshin Impact game/YuanShen_Data");
    let genshin = genshin_dir.join("YuanShen.exe");
    fx.write_bytes(r"HoYoPlay/games/Genshin Impact game/YuanShen.exe", b"exe");

    let star_rail_dir = fx.mkdir(r"Star Rail/Games");
    fx.write_bytes(r"Star Rail/Games/UnityPlayer.dll", b"unity");
    fx.mkdir(r"Star Rail/Games/StarRail_Data");
    let star_rail = star_rail_dir.join("StarRail.exe");
    fx.write_bytes(r"Star Rail/Games/StarRail.exe", b"exe");

    let wuthering_root = fx.mkdir(r"Kuro/Wuthering Waves Game");
    fx.mkdir(r"Kuro/Wuthering Waves Game/Client/Binaries/Win64");
    let paks = fx.mkdir(r"Kuro/Wuthering Waves Game/Client/Content/Paks");
    fx.write_bytes(paks.join("pakchunk0-WindowsNoEditor.pak"), b"pak");
    let wuthering = fx
        .mkdir(r"Kuro/Wuthering Waves Game/Client/Binaries/Win64")
        .join("Client-Win64-Shipping.exe");
    fx.write_bytes(
        r"Kuro/Wuthering Waves Game/Client/Binaries/Win64/Client-Win64-Shipping.exe",
        b"exe",
    );

    let lib = Library::from_discovered(Vec::new(), &HashSet::new());

    assert_eq!(lib.identify(&genshin), Some("Genshin Impact".to_string()));
    assert_eq!(lib.identify(&star_rail), Some("Star Rail".to_string()));
    assert_eq!(
        lib.identify(&wuthering),
        Some("Wuthering Waves".to_string())
    );
    assert_eq!(heuristic::game_root_score(&genshin_dir), Some(12));

    // The same package must not turn an updater or helper into a game.
    assert_eq!(lib.identify(&genshin_dir.join("Launcher.exe")), None);
    assert_eq!(
        lib.identify(&wuthering_root.join(r"Client/Binaries/Win64/Client-Win64-Shipping.dll")),
        None,
    );
}

#[test]
fn engine_signatures_require_multiple_package_markers() {
    let fx = TempFixture::new("heuristic-negative");
    let weak_dir = fx.mkdir(r"Apps/UnityTool");
    fx.write_bytes(r"Apps/UnityTool/UnityPlayer.dll", b"unity");
    let weak_exe = weak_dir.join("UnityTool.exe");
    fx.write_bytes(r"Apps/UnityTool/UnityTool.exe", b"exe");

    let paks_only = fx.mkdir(r"Apps/PaksTool");
    fx.mkdir(r"Apps/PaksTool/Content/Paks");
    fx.write_bytes(r"Apps/PaksTool/Content/Paks/tool.pak", b"pak");
    let paks_exe = paks_only.join("PaksTool.exe");
    fx.write_bytes(r"Apps/PaksTool/PaksTool.exe", b"exe");

    let lib = Library::from_discovered(Vec::new(), &HashSet::new());
    assert_eq!(lib.identify(&weak_exe), None);
    assert_eq!(lib.identify(&paks_exe), None);
    assert_eq!(heuristic::game_root_score(&weak_dir), None);
    assert_eq!(heuristic::game_root_score(&paks_only), None);
}
