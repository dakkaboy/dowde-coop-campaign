# DoW:DE co-op campaign (Kronus / Kaurava)

Work in progress. Standalone mod for Warhammer 40,000: Dawn of War - Definitive Edition: the Dark Crusade and Soulstorm campaigns played by 2-3 people. Unification is not required.

## What is in place

- `KronusCoopMod.dll` (Rust): module DLL (`GetDllInterface` / `GetDllVersion`, proxies the game campaign module selected by `KronusCoop\campaign_module.txt`: `dc` for `DXP2Mod.dll`, otherwise `DXP3Mod.dll`), plus the campaign state mirror: capture state to `.cmp` (`SGMM/SGFI/MMCS`), apply a received `.cmp` via the engine loader, host-side auto-snapshots on state change, client-side apply. Files: `KronusCoop\sync\host_snapshot.cmp`, `incoming.cmp`, logs in `KronusCoop\metamap.log`. Role: env `KRONUS_SYNC=host|client` or `metamap_sync_set_role`.
- Co-op screen (in the same DLL, `src/ui.rs`): main menu gets a "Кооператив" entry, the screen has host / port / password fields and Host / Join buttons; the request is written to `KronusCoop\coop_request.txt` (`ACTION`, `HOST`, `PORT`, `PASSWORD`), log in `KronusCoop\coop_ui.log`. No separate C++ UI DLL is needed.
- Module files: `KronusCoop.module` (Soulstorm runtime, DXP3) and `KronusCoopDC.module` (Dark Crusade runtime, DXP2).

## Planned behaviour

- Two modes: (1) host campaign with mirrored state, friends join the host's campaign battles as allies; (2) shared campaign without mirror: own commander per player, alternating turns, AI battles solo with the other player as observer, PvP battle when one attacks the other.
- Campaign battles are started as network sessions from the campaign map, not from the Skirmish list.

## Layout

- `src/` - Rust crate (`kronus-coop-mod`, cdylib `KronusCoopMod.dll`). `lib.rs` - module exports and backend proxy; `metamap.rs` - campaign state capture/apply, sync; `ui.rs` - UI hook (`UI::ScreenManager::Update`), "Кооператив" button, `CoopMenu` screen, field reading, `coop_request.txt`; `net.rs` - network layer driven by `coop_request.txt` on the main thread: `ACTION=host` creates a `LobbyGameSpy` room for `coop_kronus_deimos_peninsula` (`sub_140d13fb0` -> `Host created`), `ACTION=join` lists sessions (`LobbyInputEvent_ListGames`), picks one matching `HOST` and sends `LobbyInputEvent_JoinGame` (with `PASSWORD`), `ACTION=start` (or a second player in the host's GameSetup) sends `LobbyInputEvent_StartGame`, calls `ReadyToStartGame` (`sub_140d46120`) and `sub_140bd6be0(app)` so the mission actually loads (verified in a single process with a simulated remote-human slot); log in `KronusCoop\coop_net.log`. Campaign battles: a hook on `sub_140bd6be0` (game start) intercepts the campaign attack flow and, instead of a local battle, hosts a network room on `coop_<scenario>.sgb` from `KronusCoop\Data\scenarios\mp` (`sub_140d13fb0`).
- `mod/` - module definitions and data copied into the game folder (including `KronusCoop\Data\art\ui\screens\mainmenu.screen` and `coopmenu.screen`, campaign map copy `coop_kronus_deimos_peninsula`, and `.scar` stubs `coop_*.scar` for the `coop_<mission>.sgb` copies of campaign missions generated from `dxp2\scenarios\sp`).
- `ui/` - `.screen` overrides (source copies) and the former C++ UI hook sources kept as a reference (ported to `src/ui.rs`, not built anymore).
- `build.ps1` - build and install script.

## Build

Requires Windows, Rust with the `stable-x86_64-pc-windows-msvc` toolchain, MSVC x64 libraries and a Windows SDK.

```
powershell -ExecutionPolicy Bypass -File build.ps1
```

Builds the crate and prints the path to `KronusCoopMod.dll`.

Build and copy the DLL and `mod\*` into the game folder:

```
powershell -ExecutionPolicy Bypass -File build.ps1 -GameDir "F:\SteamLibrary\steamapps\common\Dawn of War Definitive Edition"
```

If the MSVC or SDK libraries are somewhere else, edit `$vcLib` and `$sdkLib` at the top of `build.ps1`.

## Install for development

Copy `KronusCoop.module` (or `KronusCoopDC.module`), `KronusCoopMod.dll`, the `KronusCoop` folder into the Dawn of War Definitive Edition folder (or run `build.ps1 -GameDir`). The old `KronusCoopUI.dll` is no longer needed (the install script removes it if present). Launch through Mod Manager with the module, or run `W40k.exe -modname KronusCoop` (`-modname KronusCoopDC`).

Large map files (`*.sgb`, `*.tga`) are not stored in git; they are taken from the game archives.
