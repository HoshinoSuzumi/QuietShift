/// Known Steam AppIDs that are redistributables, runtimes, desktop utilities,
/// VR shells, or creative software rather than playable games.
const EXCLUDED_STEAM_APPIDS: &[u64] = &[
    228980,  // Steamworks Common Redistributables
    250820,  // SteamVR
    365670,  // Blender
    388080,  // Borderless Gaming
    431730,  // Aseprite
    431960,  // Wallpaper Engine
    993090,  // Lossless Scaling
    1070560, // Steam Linux Runtime
    1325860, // VTube Studio
    1391110, // Steam Linux Runtime - Soldier
    1628350, // Steam Linux Runtime - Sniper
];

/// Exact lowercased app titles known to be desktop apps, utilities, or redistributables.
const EXCLUDED_APP_NAMES: &[&str] = &[
    "steamworks common redistributables",
    "wallpaper engine",
    "lossless scaling",
    "borderless gaming",
    "vtube studio",
    "live2dviewerex",
    "desktop mate",
    "soundpad",
    "fps monitor",
    "3dmark",
    "pcmark 10",
    "steamvr",
    "controller companion",
    "displayfusion",
    "aseprite",
    "blender",
    "obs studio",
    "crosshair x",
    "ovr toolkit",
    "xsoverlay",
    "translucenttb",
    "epic games launcher",
    "epic online services",
    "unreal engine",
    "twinmotion",
    "quixel bridge",
    "gog galaxy",
];

/// Substrings in an app title that clearly denote a non-game tool, redistributable,
/// server, soundtrack, or desktop utility.
const EXCLUDED_APP_NAME_SUBSTRINGS: &[&str] = &[
    "redistributable",
    "steamworks common",
    "wallpaper engine",
    "壁纸引擎",
    "steam linux runtime",
    "dedicated server",
    "authoring tools",
    "modding tools",
    "creation kit",
    "unreal engine ",
    "epic online services",
];

/// Suffixes on an app title that denote non-game companion items.
const EXCLUDED_APP_NAME_SUFFIXES: &[&str] = &[
    " sdk",
    " soundtrack",
    " original soundtrack",
    " ost",
    " artbook",
    " digital artbook",
    " server",
    " editor",
    " benchmark",
    " launcher",
    " modding tool",
    " mod tools",
];

/// Install directory basenames that are never playable games.
const EXCLUDED_INSTALL_DIRS: &[&str] = &[
    "steamworks shared",
    "wallpaper_engine",
    "steamvr",
    "lossless scaling",
    "borderless gaming",
    "vtube studio",
    "epic online services",
];

/// Returns `true` if a Steam AppID is explicitly known to be a non-game.
pub(crate) fn is_excluded_steam_appid(appid: u64) -> bool {
    EXCLUDED_STEAM_APPIDS.contains(&appid)
}

/// Returns `true` if an installed title or install directory name represents a known
/// non-game (redistributable, desktop utility, launcher, server, soundtrack, SDK, etc.).
pub(crate) fn is_excluded_app(name: &str, install_dir_name: Option<&str>) -> bool {
    let lower_name = name.trim().to_lowercase();
    if lower_name.is_empty() {
        return true;
    }

    if EXCLUDED_APP_NAMES.contains(&lower_name.as_str()) {
        return true;
    }

    if lower_name.starts_with("proton ") {
        return true;
    }

    if EXCLUDED_APP_NAME_SUBSTRINGS
        .iter()
        .any(|needle| lower_name.contains(needle))
    {
        return true;
    }

    if EXCLUDED_APP_NAME_SUFFIXES
        .iter()
        .any(|suffix| lower_name.ends_with(suffix))
    {
        return true;
    }

    if let Some(dir) = install_dir_name {
        let lower_dir = dir.trim().to_lowercase();
        if EXCLUDED_INSTALL_DIRS.contains(&lower_dir.as_str()) {
            return true;
        }
    }

    false
}

/// Subdirectory names (lowercased) inside a game install root whose executables
/// are redistributables, launchers, anti-cheat services, crash handlers, helpers,
/// or bonus/non-game tools.
const EXCLUDED_SUBDIRS: &[&str] = &[
    "_commonredist",
    "commonredist",
    "redist",
    "redistributable",
    "redistributables",
    "directx",
    "vcredist",
    "dotnet",
    "dotnetfx",
    "physx",
    "openal",
    "prereq",
    "prerequisites",
    "installers",
    "installer",
    "support",
    "extras",
    "bonus",
    "ost",
    "soundtrack",
    "artbook",
    "manual",
    "manuals",
    "sdk",
    "modtools",
    "modding",
    "tools",
    "editor",
    "dedicatedserver",
    "dedicated_server",
    "easyanticheat",
    "easyanticheat_eos",
    "battleye",
    "vanguard",
    "punkbuster",
    "nprotect",
    "gameguard",
    "wellbia",
    "xigncode",
    "anticheat",
    "crashreporter",
    "crashhandler",
    "crashpad",
    "bugsplat",
    "cef",
    "webhelper",
    "updater",
    "patcher",
    "launcher",
    "launchers",
    "dowser",
    "redprelauncher",
    "larilauncher",
    "2klauncher",
];

/// Exact lowercased executable stems (without `.exe`) to reject even when inside
/// a valid game install directory.
const EXCLUDED_EXE_STEMS: &[&str] = &[
    // Redistributables, installers, uninstallers
    "dxsetup",
    "dxwebsetup",
    "vcredist",
    "vcredist_x86",
    "vcredist_x64",
    "vc_redist.x86",
    "vc_redist.x64",
    "vc_redist.arm64",
    "dotnetfx",
    "ndp48-web",
    "oalinst",
    "physx",
    "setup",
    "install",
    "installer",
    "uninstall",
    "uninst",
    "unins000",
    "unins001",
    "unins002",
    "msiexec",
    "cleanup",
    "touchup",
    "activationui",
    "installscript",
    // Crash handlers & diagnostics
    "crashhandler",
    "crashhandler64",
    "crashpad_handler",
    "crashreportclient",
    "crashreporter",
    "unitycrashhandler32",
    "unitycrashhandler64",
    "bsndrpt",
    "bsndrpt64",
    "bugsplat",
    "bugsplathd",
    "bugsplathd64",
    "senddmp",
    "werfault",
    "minidump",
    "dumpuploader",
    "dxdiag",
    "sysinfo",
    // Webviews, browsers, overlays, runtime/scripting helpers
    "cefprocess",
    "cefsharp.browsersubprocess",
    "chromium",
    "webhelper",
    "steamwebhelper",
    "epicwebhelper",
    "zfgamebrowser",
    "qtwebengineprocess",
    "msedgewebview2",
    "webview2",
    "awesomium_process",
    "cohtml",
    "gameoverlayui",
    "overlay",
    "discord-rpc",
    "node",
    "nodejs",
    "python",
    "pythonw",
    "cmd",
    "powershell",
    "pwsh",
    "conhost",
    "wscript",
    "cscript",
    "rundll32",
    "regsvr32",
    "7z",
    "7za",
    "ffmpeg",
    "ffprobe",
    "curl",
    "aria2c",
    "adb",
    // Anti-cheat & bootstrappers
    "easyanticheat",
    "easyanticheat_setup",
    "easyanticheat_eos",
    "easyanticheat_eos_setup",
    "start_protected_game",
    "beservice",
    "beservice_x64",
    "belauncher",
    "install_battleye",
    "uninstall_battleye",
    "punkbuster",
    "pbsvc",
    "pbsetup",
    "gamemon",
    "gamemon64",
    "vgc",
    "vgtray",
    "eac_launcher",
    "anticheat",
    // Launchers, updaters, patchers, config/mod/editor utilities
    "launcher",
    "gamelauncher",
    "prelauncher",
    "redprelauncher",
    "larilauncher",
    "dowser",
    "paradoxlauncher",
    "2klauncher",
    "rockstarlauncher",
    "epicgameslauncher",
    "steam",
    "steamservice",
    "galaxyclient",
    "galaxyclienthelper",
    "galaxycommunication",
    "uplay",
    "upc",
    "ubisoftconnect",
    "eadesktop",
    "ealocalhostsvc",
    "origin",
    "battle.net",
    "updater",
    "autoupdater",
    "patcher",
    "autopatcher",
    "config",
    "configuration",
    "configtool",
    "configurator",
    "settings",
    "setup_config",
    "benchmark",
    "modmanager",
    "modlauncher",
    "creationkit",
    "hammer",
    "worldbuilder",
    "editor",
    "unrealeditor",
    "ue4editor",
    "ue5editor",
    "unrealed",
    "unrealcefsubprocess",
    "shadercompileworker",
    "unrealpak",
    "unrealversionselector",
    // Known desktop non-game executables (defense in depth)
    "wallpaper32",
    "wallpaper64",
    "ui32",
    "webwallpaper32",
    "applicationwallpaperinject32",
    "applicationwallpaperinject64",
    "borderlessgaming",
    "losslessscaling",
    "vtube studio",
];

/// Returns `true` if the executable (given as lowercased path components strictly
/// inside a matched game directory) should be rejected as a non-game binary.
pub(crate) fn is_excluded_executable(relative_components: &[String]) -> bool {
    let Some((file_name, subdirs)) = relative_components.split_last() else {
        return true;
    };

    // Only consider Windows `.exe` binaries.
    let Some(stem) = file_name.strip_suffix(".exe") else {
        return true;
    };
    if stem.is_empty() {
        return true;
    }

    // Reject executables located inside known non-game subdirectories.
    for dir in subdirs {
        let d = dir.as_str();
        if EXCLUDED_SUBDIRS.contains(&d)
            || d.contains("redist")
            || d.contains("anticheat")
            || d.contains("crashreport")
            || d.contains("crashhandler")
            || d.ends_with("launcher")
        {
            return true;
        }
    }

    // Exact stem match.
    if EXCLUDED_EXE_STEMS.contains(&stem) {
        return true;
    }

    // High-signal substrings on the executable stem.
    if stem.contains("crashhandler")
        || stem.contains("crashreport")
        || stem.contains("crashpad")
        || stem.contains("bugsplat")
        || stem.contains("bugreport")
        || stem.contains("errorreport")
        || stem.contains("minidump")
        || stem.contains("redistrib")
        || stem.contains("directx")
        || stem.contains("physx")
        || stem.contains("webhelper")
        || stem.contains("browsersubprocess")
        || stem.contains("cefsubprocess")
        || stem.contains("webview")
        || stem.contains("easyanticheat")
        || stem.contains("battleye")
        || stem.contains("anticheat")
        || stem.contains("overlayui")
        || stem.contains("wallpaper")
        || stem.contains("dedicatedserver")
        || stem.contains("gameserver")
        || stem.contains("server-win64-shipping")
    {
        return true;
    }

    // High-signal prefixes.
    if stem.starts_with("vcredist")
        || stem.starts_with("vc_redist")
        || stem.starts_with("dxsetup")
        || stem.starts_with("dxwebsetup")
        || stem.starts_with("dotnet")
        || stem.starts_with("ndp4")
        || stem.starts_with("unins0")
        || stem.starts_with("uninstall")
        || stem.starts_with("setup_")
    {
        return true;
    }

    // High-signal suffixes (chosen to avoid colliding with game titles like `Observer.exe`).
    if stem.ends_with("launcher")
        || stem.ends_with("launcher32")
        || stem.ends_with("launcher64")
        || stem.ends_with("launcher_x64")
        || stem.ends_with("launcher_x86")
        || stem.ends_with("prelauncher")
        || stem.ends_with("installer")
        || stem.ends_with("uninstaller")
        || stem.ends_with("_setup")
        || stem.ends_with("-setup")
        || stem.ends_with("redist")
        || stem.ends_with("helper")
        || stem.ends_with("helper32")
        || stem.ends_with("helper64")
        || stem.ends_with("updater")
        || stem.ends_with("patcher")
        || stem.ends_with("configtool")
        || stem.ends_with("configurator")
        || stem.ends_with("_config")
        || stem.ends_with("-config")
        || stem.ends_with("_server")
        || stem.ends_with("-server")
        || stem.ends_with("server64")
        || stem.ends_with("server32")
        || stem.ends_with("_editor")
        || stem.ends_with("-editor")
        || stem.ends_with("_tool")
        || stem.ends_with("-tool")
        || stem.ends_with("_tools")
        || stem.ends_with("-tools")
        || stem.ends_with("_eac")
        || stem.ends_with("_eac_eos")
        || stem.ends_with("benchmark")
    {
        return true;
    }

    false
}
