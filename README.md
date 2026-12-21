# DoW:DE co-op campaign (Kronus / Kaurava)

Work in progress. Standalone mod for Warhammer 40,000: Dawn of War - Definitive Edition: the Dark Crusade and Soulstorm campaigns played by 2-3 people. Unification is not required.

## What is in place

- `KronusCoopMod.dll` (Rust): module DLL (`GetDllInterface` / `GetDllVersion`, proxies the game campaign module selected by `KronusCoop\campaign_module.txt`: `dc` for `DXP2Mod.dll`, otherwise `DXP3Mod.dll`), plus the campaign state mirror: capture state to `.cmp` (`SGMM/SGFI/MMCS`), apply a received `.cmp` via the engine loader, host-side auto-snapshots on state change, client-side apply. Files: `KronusCoop\sync\host_snapshot.cmp`, `incoming.cmp`, logs in `KronusCoop\metamap.log`. Role: env `KRONUS_SYNC=host|client` or `metamap_sync_set_role`.
- Co-op screen: main menu gets a "Кооператив" entry, the screen has host / port / password fields and Host / Join buttons; the request is written to `KronusCoop\coop_request.txt` (`ACTION`, `HOST`, `PORT`, `PASSWORD`).
- Module files: `KronusCoop.module` (Soulstorm runtime, DXP3) and `KronusCoopDC.module` (Dark Crusade runtime, DXP2).

## Planned behaviour

- Two modes: (1) host campaign with mirrored state, friends join the host's campaign battles as allies; (2) shared campaign without mirror: own commander per player, alternating turns, AI battles solo with the other player as observer, PvP battle when one attacks the other.
- Campaign battles are started as network sessions from the campaign map, not from the Skirmish list.

## Layout

- `src/` - Rust crate (`kronus-coop-mod`, cdylib `KronusCoopMod.dll`). `lib.rs` - module exports and backend proxy; `metamap.rs` - campaign state capture/apply, sync.
- `mod/` - module definitions and scenario scripts copied into the game folder.
- `ui/` - `.screen` overrides for the main menu and the co-op screen, plus the C++ UI hook sources (to be merged into the Rust DLL).
- `tools/metamap/` - Python helpers for the campaign save format (Chunky reader/patcher).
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

Copy `KronusCoop.module` (or `KronusCoopDC.module`), `KronusCoopMod.dll`, the `KronusCoop` folder and the UI DLL into the Dawn of War Definitive Edition folder. Launch through Mod Manager with the module, or run `W40k.exe -modname KronusCoop` (`-modname KronusCoopDC`).

Large map files (`*.sgb`, `*.tga`) are not stored in git; they are taken from the game archives.
