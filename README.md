# DoW:DE co-op campaign (Kronus / Kaurava)

Work in progress. Standalone mod for Warhammer 40,000: Dawn of War - Definitive Edition: the Dark Crusade and Soulstorm campaigns played by 2-3 people. Unification is not required.

## Planned behaviour

- Main menu gets a "Co-op" entry, with a screen for host, port and password and Host / Join buttons.
- The host plays the normal campaign map (Kronus, then Kaurava). Campaign battles are started as network sessions, friends join the battle.
- The host's campaign state is mirrored to the clients: same territory map, same attacks, wargear and promotions visible on every machine.
- Own module: `KronusCoop.module`, `KronusCoopMod.dll` (Rust), mission scenarios and scripts.

## Layout

- `src/` - Rust crate, cdylib `KronusCoopMod.dll`, exports `GetDllInterface` and `GetDllVersion`. Currently a proxy that forwards to the stock `DXP2Mod.dll`.
- `mod/` - files copied into the game folder: `KronusCoop.module`, scenario scripts.
- `build.ps1` - build and install script.
- Reverse engineering notes are kept locally, outside the repository.

## Build

Requires Windows, Rust with the `stable-x86_64-pc-windows-msvc` toolchain, MSVC x64 libraries and a Windows SDK.

```
powershell -ExecutionPolicy Bypass -File build.ps1
```

Builds the crate and prints the path to `KronusCoopMod.dll`.

To build and copy the DLL and `mod\*` into the game folder:

```
powershell -ExecutionPolicy Bypass -File build.ps1 -GameDir "F:\SteamLibrary\steamapps\common\Dawn of War Definitive Edition"
```

If the MSVC or SDK libraries are somewhere else, edit `$vcLib` and `$sdkLib` at the top of `build.ps1`.

## Install for development

Copy `KronusCoop.module`, `KronusCoopMod.dll` and the `KronusCoop` folder into the Dawn of War Definitive Edition folder. Launch through Mod Manager with the `KronusCoop` module, or run `W40k.exe -modname KronusCoop`.

Large map files (`*.sgb`, `*.tga`) are not stored in git; they are taken from the game archives.
