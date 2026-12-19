# `qs-games`

Local, read-only Windows 11 game library discovery and executable identification for Steam, Epic Games, GOG, and launcher-independent packaged games.

## Public API

```rust
use std::path::Path;
use qs_games::Library;

let library = Library::discover();
println!("Indexed {} installed games", library.len());

if let Some(game_name) = library.identify(Path::new(r"D:\我的游戏\SteamLibrary\steamapps\common\Hades\x64\Hades.exe")) {
    println!("Running game: {game_name}");
}
```

## Discovery Sources (Local Read-Only)

- **Steam**: Reads `HKCU\Software\Valve\Steam` (`SteamPath`, `SteamExe`), `HKLM\SOFTWARE\Valve\Steam` (32-bit and 64-bit views, `InstallPath`), and standard fallback directories; parses `steamapps\libraryfolders.vdf` and `config\libraryfolders.vdf` (both modern and legacy formats, with UTF-8/UTF-16 BOM and Chinese/Unicode path support); scans `steamapps\appmanifest_*.acf`.
- **Epic Games**: Reads `EpicGamesLauncher` `AppDataPath` from registry and `%ProgramData%\Epic\EpicGamesLauncher\Data\Manifests`, parsing `.item` JSON manifests while skipping incomplete installs, non-executables, DLCs, engines, and non-game applications.
- **GOG**: Enumerates `GOG.com\Games\*` under `HKLM` (32-bit/64-bit views) and `HKCU`, skipping DLC entries (`dependsOn`).
- **Launcher-independent fallback**: When no launcher manifest matches, recognizes strong packaged-game signatures for Unity (`UnityPlayer.dll` or `GameAssembly.dll` together with a `*_Data` directory) and Unreal (`Binaries\Win64` together with a `Content\Paks` directory containing `.pak` files). This covers games installed through standalone launchers without requiring a launcher-specific integration.

## Matching & Filtering Behavior

- **Path-component-aware lookup**: Case-insensitive, separator-agnostic (`/` and `\`), handles Windows verbatim prefixes (`\\?\C:\...`) and lexical `.`/`..`, prevents prefix collisions (`Halo` will not match `HaloInfinite`), and picks the deepest install root when directories nest.
- **Broad directory rejection**: Rejects drive roots, system/profile directories (`Windows`, `Program Files`, `Users\<name>`, `AppData`, `Temp`, etc.), and store/library container roots (`steamapps`, `steamapps\common`, `Epic Games`, `GOG Games`, etc.).
- **Non-game & helper filtering**: Rejects known non-game apps (e.g. Wallpaper Engine, Steamworks Common Redistributables, SteamVR, Lossless Scaling, Borderless Gaming, dedicated servers, soundtracks, Unreal Engine) as well as redistributables, launchers, crash handlers, anti-cheat bootstrappers, webviews/browser helpers, and config/install utilities inside game folders.
- **Caller expectation**: `Library::identify` performs local path matching and reads only a small number of files and directories near the executable when the manifest index has no match. It uses no network, subprocess, or system changes. Pair it with a foreground-window check in the caller so background helper processes are not treated as active gameplay.
