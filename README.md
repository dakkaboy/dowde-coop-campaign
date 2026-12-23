# DoW:DE co-op campaign (Kronus / Kaurava)

Standalone mod for Warhammer 40,000: Dawn of War - Definitive Edition. Adds a co-op campaign mode to Dark Crusade and Soulstorm. Unification is not required.

## Status

- Mode 1 (host campaign, mirrored state, co-op battles) is implemented for Dark Crusade and Soulstorm.
- Mode 2 (shared campaign without a mirror, alternating turns, PvP) is not implemented.
- The mod has been tested on one PC with a simulated second player. A real join through RLink on two PCs has not been tested: two instances on one Steam account make RLink kick the host, so this needs a second PC and Steam account.

## Behaviour

- Main menu has a "Кооператив" entry. The screen stores host filter, TCP port and password in `KronusCoop\coop_request.txt`.
- Host (`Создать игру`): creates an RLink lobby. When the host attacks a province, the campaign battle hook opens a network room on a co-op copy of that mission instead of a single-player battle.
- Client (`Подключиться`): lists RLink sessions, picks one matching the host name, sends `JoinGame` with the password. When the host opens a battle room, the host sends a `KRNE` event over the existing sync connection and the client starts the join flow automatically.
- Slots: both humans play the host's campaign race on team 0. AI defenders use the race that owns the attacked province (or the stronghold faction). On provinces up to 3 AI slots are used; strongholds use up to 7.
- Shared base and shared control: the host (slot 0) owns the only base, army and economy. The remote player's engine-spawned base and units are removed; both humans stay on team 0, and the remote player has no units or buildings of his own. The mod adds shared control over the host's squads and buildings (`src/control.rs`): team-0 humans can select and order them, and a host-authoritative controller table enforces "first taker holds": whoever first selects a unit or issues an order to it holds control until releasing it (deselecting or selecting something else; `End` force-releases the currently selected local units). The other player can view and select it, but his orders are denied in the command validation hook. Controller state is replicated to both clients over TCP (`CTRL CLAIM/RELEASE`, `KRNE kind=2`).
- Visual control markers, without chat/system messages: a coloured diamond is drawn in the world above each controlled unit/building (blue for host, orange for guest, `src/overlay.rs`), and the selection panel shows `HOST CONTROLS` (blue) or `GUEST CONTROLS` (orange). Both update on takeover and disappear on release.
- Battle result: a win sets the province owner to the player's race, adds +150 influence, captures the host campaign state to `savegame*.cmp` and opens the meta-map automatically. A loss leaves the save unchanged and also returns to the meta-map. Game Over dialogs are skipped in campaign battles.
- Mirror: the host publishes campaign snapshots (`.cmp`) over TCP; the client applies them through the game's campaign loader, including while in the menu or meta-map. The port and password come from the co-op screen.
- Maps: 37 Kronus co-op missions (`coop_*.sgb`) and 40 Kaurava co-op missions (`coop_ss_*.sgb`). 11 Kronus and 9 Soulstorm scripted missions (strongholds and special provinces) have full co-op scripts; the rest use the generic co-op script. Large map files are generated from the game archives and shipped in the release archive, not in git.

## Layout

- `src/` - Rust crate (`kronus-coop-mod`, cdylib `KronusCoopMod.dll`): module exports and campaign backend proxy (`lib.rs`), campaign state capture/apply, result hooks, influence and race selection (`metamap.rs`), co-op screen and controller badges (`ui.rs`), world-space controller markers (`overlay.rs`), shared-control controller table, command validation and unit/building hooks (`control.rs`), lobby/join/start/slots and battle hooks (`net.rs`), TCP mirror and control/battle events (`syncnet.rs`), paused mode 2 world model (`world.rs`).
- `mod/` - module files, UI screen overrides, `CoopBase.scar` and co-op `.scar` scripts.
- `ui/` - screen override sources and the old C++ UI reference (not built).
- `build.ps1` - build and install script.

## Build

Requires Windows, Rust with the `stable-x86_64-pc-windows-msvc` toolchain, MSVC x64 libraries and a Windows SDK.

```
powershell -ExecutionPolicy Bypass -File build.ps1
```

Build and copy the DLL and `mod\*` into the game folder:

```
powershell -ExecutionPolicy Bypass -File build.ps1 -GameDir "F:\SteamLibrary\steamapps\common\Dawn of War Definitive Edition"
```

If the MSVC or SDK libraries are somewhere else, edit `$vcLib` and `$sdkLib` at the top of `build.ps1`.

## Install

Copy `KronusCoop.module` (Soulstorm, backend DXP3), `KronusCoopDC.module` (Dark Crusade, backend DXP2), `KronusCoopMod.dll` and the `KronusCoop` folder into the game folder. The backend is selected by `KronusCoop\campaign_module.txt` (`ss` or `dc`). Launch through a Mod Manager or run `W40k.exe -modname KronusCoop` (Soulstorm) or `-modname KronusCoopDC` (Dark Crusade).

## Known limits

- Shared control and its visual markers were verified on one PC with a simulated remote player (DC and Soulstorm): claims, denials, release, TCP replication and screenshots. A real two-client RLink battle was not tested.
- The world-space marker is drawn through a hook on the Direct3D 9 device (`EndScene`); its device signature matches the current `d3d9.dll`. If that changes, the world marker is skipped and the selection-panel badge still works.
- A real two-PC RLink join, real network battle and auto-join after returning from a battle were not tested.
- Attacking a province from the meta-map UI was not clicked through; the equivalent programmatic attack path was used.
- Influence reward is a flat +150 per captured province. Promotions, wargear and turn income are handled by the host campaign itself, not by this mod.
- Some buildings and strategic points in Soulstorm stronghold scripts fail to place in multiplayer mode (non-fatal warnings); the missions still start and finish.
- Mode 2 code (`world.rs`, `KRNW` frames) is present but paused.
