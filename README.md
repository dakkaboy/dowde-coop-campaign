# DoW:DE co-op campaigns

Standalone mod for Warhammer 40,000: Dawn of War - Definitive Edition. Adds a co-op campaign mode to Dawn of War, Winter Assault, Dark Crusade and Soulstorm. Unification is not required.

## Status

- Mode 1 (host campaign, co-op battles, mirrored state where the campaign has a meta-map) is implemented for original Dawn of War, Winter Assault (Order and Disorder), Dark Crusade and Soulstorm.
- Mode 2 (shared campaign without a mirror, alternating turns, PvP) is not implemented.
- The mod has been tested on one PC with a simulated second player. A real join through RLink on two PCs has not been tested: two instances on one Steam account make RLink kick the host, so this needs a second PC and Steam account.

## Behaviour

- Main menu has a "Кооператив" entry. The screen stores the host address, TCP port and password in `KronusCoop\coop_request.txt`.
- Host (`Создать игру`): creates an RLink lobby and starts the TCP sync server. When the host attacks a province, the campaign battle hook opens a network room on a co-op copy of that mission instead of a single-player battle.
- Client (`Подключиться`): opens the `CoopRooms` window listing RLink rooms found by periodic `ListGames`. Clicking a room backfills host/port/password, starts the TCP sync client to the address in the host field (`<SteamName>@<IP>` or a bare IP; the address is not taken from the RLink descriptor), closes the window and sends `JoinGame` for the selected room with the password. When the host opens a battle room, a `KRNE` event over the existing sync connection switches the join to the new room automatically.
- Host cursor in the campaign: while the host is on a campaign/meta-map screen, the mod passively reads the mouse position (`GetCursorPos`/`ScreenToClient`; no hooks, clipping or cursor movement) and sends it at ~25 Hz as `KRNE kind=4`. The client draws a separate crimson arrow/diamond marker in the Direct3D overlay at the same screen position; it disappears when frames stop for 1.5 s.
- Original Dawn of War and Winter Assault (linear campaigns): separate modules `KronusCoopDoW.module` (marker `dow`, backend `W40kMod`) and `KronusCoopWA.module` (marker `wa`, backend `WXPMod`) using the `KronusCoopLin` data folder. When the host starts a campaign mission, the hook opens a network room on the co-op copy `coop_<mission>`; the client auto-joins and fights as the same race on the shared base. Campaign progress and mission chain stay in the host's game; there is no meta-map state mirror for the linear campaigns.
- Slots: both humans play the host's campaign race on team 0. AI defenders use the race that owns the attacked province (or the stronghold faction). On provinces up to 3 AI slots are used; strongholds use up to 7.
- Shared base and shared control: the host (slot 0) owns the only base, army and economy. The remote player's engine-spawned base and units are removed; both humans stay on team 0, and the remote player has no units or buildings of his own. The mod adds shared control over the host's squads and buildings (`src/control.rs`): team-0 humans can select and order them, and a host-authoritative controller table enforces "first taker holds": whoever first selects a unit or issues an order to it holds control until releasing it (deselecting or selecting something else; `End` force-releases the currently selected local units). The other player can view and select it, but his orders are denied in the command validation hook. Controller state is replicated to both clients over TCP (`CTRL CLAIM/RELEASE`, `KRNE kind=2`).
- Visual control markers, without chat/system messages: a coloured diamond is drawn in the world above each controlled unit/building (blue for host, orange for guest, `src/overlay.rs`), and the selection panel shows `HOST CONTROLS` (blue) or `GUEST CONTROLS` (orange). Both update on takeover and disappear on release.
- Battle result: a win sets the province owner to the player's race, adds +150 influence, captures the host campaign state to `savegame*.cmp` and opens the meta-map automatically. A loss leaves the save unchanged and also returns to the meta-map. Game Over dialogs are skipped in campaign battles.
- Mirror: the host publishes campaign snapshots (`.cmp`) over TCP; the client applies them through the game's campaign loader, including while in the menu or meta-map. The port and password come from the co-op screen.
- Maps: 37 Kronus (`coop_*.sgb`), 40 Kaurava (`coop_ss_*.sgb`) and 23 linear campaign missions (`coop_ms*.scar` wrappers in the repo; `.sgb` generated from the game archives). 11 Kronus and 9 Soulstorm scripted missions have full co-op scripts; 23 linear missions (11 Dawn of War, 6 Winter Assault Order, 6 Disorder) have co-op mission scripts. Large map files are shipped in the release archive, not in git.

## Layout

- `src/` - Rust crate (`kronus-coop-mod`, cdylib `KronusCoopMod.dll`): module exports and campaign backend proxy (`lib.rs`), campaign state capture/apply, result hooks, influence and race selection (`metamap.rs`), co-op screen and controller badges (`ui.rs`), world-space controller markers (`overlay.rs`), shared-control controller table, command validation and unit/building hooks (`control.rs`), lobby/join/start/slots and battle hooks (`net.rs`), TCP mirror and control/battle events (`syncnet.rs`), paused mode 2 world model (`world.rs`).
- `mod/` - module files (`KronusCoop*.module`), UI screen overrides, `CoopBase.scar`, DC/SS scripts in `KronusCoop`, linear mission scripts and campaign files in `KronusCoopLin`.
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

Copy `KronusCoop.module` (Soulstorm, backend DXP3), `KronusCoopDC.module` (Dark Crusade, backend DXP2), `KronusCoopDoW.module` (original Dawn of War, backend W40kMod), `KronusCoopWA.module` (Winter Assault, backend WXPMod), `KronusCoopMod.dll`, the `KronusCoop` folder and the `KronusCoopLin` folder into the game folder. Each module selects its backend from the launched module name (`-modname KronusCoop`, `KronusCoopDC`, `KronusCoopDoW` or `KronusCoopWA`); `KronusCoop\campaign_module.txt` is only a fallback. Start the game normally and pick the co-op module in the game's Mods menu, or launch it from the game's Mod Manager / a shortcut with `W40k.exe -wkdir . -modname <module> -nomovies`. Do not pass `-dev`: with `-dev` the game advertises a lobby that other accounts cannot see in the multiplayer list. No separate launcher or Unification install is needed.

## Known limits

- Shared control and its visual markers were verified on one PC with a simulated remote player (DC and Soulstorm): claims, denials, release, TCP replication and screenshots. A real two-client RLink battle was not tested.
- The world-space marker is drawn through a hook on the Direct3D 9 device (`EndScene`); its device signature matches the current `d3d9.dll`. If that changes, the world marker is skipped and the selection-panel badge still works.
- A real two-PC RLink join (room visibility after dropping `-dev`, password-protected `JoinGame`, receiving `seq=1`, auto-rejoin to a province battle room) and a real network battle were not tested. The room list, room selection, ListGames/JoinGame requests and cursor overlay were verified with synthetic rooms, logs, a TCP emulator and single-process screenshots.
- The sync connection address still comes from the host field on the co-op screen; it is not extracted from the RLink room descriptor.
- Cursor sending is gated to campaign/meta-map screens; in parked tests that gate was forced with `KRONUS_CURSOR_FORCE=1`, and the negative test outside the campaign sent no cursor frames.
- Attacking a province from the meta-map UI was not clicked through; the equivalent programmatic attack path was used.
- Influence reward is a flat +150 per captured province. Promotions, wargear and turn income are handled by the host campaign itself, not by this mod.
- Linear Dawn of War / Winter Assault missions: all 23 have co-op scripts and have been started in a co-op room in single-process tests; 21 of 23 were clean in the final pass. `ms03` sometimes logs a NIS-mode error for the Force Commander, and `ms08` intermittently stalled at SCAR pre-sim init (both passed cleanly in earlier runs). Full play-through and win/lose checks for every linear mission were not done.
- Some buildings and strategic points in Soulstorm stronghold scripts fail to place in multiplayer mode (non-fatal warnings); the missions still start and finish.
- Mode 2 code (`world.rs`, `KRNW` frames) is present but paused.
