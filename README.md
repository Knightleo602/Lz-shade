# lzshade

A lazy ReShade and shader manager for Final Fantasy XIV on Linux.

It installs the ReShade add-on build into an XIVLauncher.Core game, puts a native
`d3dcompiler_47.dll` into the Wine prefix, and keeps the
[gposingway](https://github.com/gposingway/gposingway) shader and preset pack up
to date, along with any extra shader repositories from GitHub. A small ReShade
add-on updates everything as the game starts, whichever launcher starts it.
Later phases add an in-game UI through a Dalamud plugin.

## Status

`lzshade status`, `install`, `update`, `uninstall`, `repo` and `auto-update`
work, and both the install and the game-start add-on have been checked in
game.

## Updating

`lzshade update` checks reshade.me and gposingway for new versions and installs
whatever is newer. It also puts back anything that has gone missing since the
install: the native `d3dcompiler_47.dll` when Wine has restored its own copy,
`dxgi.dll`, the shader and preset folders, and `ReShade.ini`. Nothing is
downloaded when everything is current.

`lzshade update --check` only lists what's out of date, and works while the
game is running. A real update waits until the game is closed.

`lzshade install --reshade-version 6.7.3` pins ReShade to that version and
updates keep it there. Running `lzshade install` without a version goes back to
the latest.

`lzshade update --download-only` fetches what's out of date without installing
it, so the next update is quick.

### Updating as the game starts

`lzshade install` also puts `lzshade.addon64`, a small ReShade add-on, in the
game folder. ReShade loads it however the game was started (XIVLauncher, Steam,
the official launcher). It runs lzshade as the game starts and holds ReShade
back from loading any shaders until lzshade is done, so nothing reads the
shader folders while they change and the shaders that load are the updated
ones. lzshade installs its own add-on first, then gposingway and the extra
repos, then ReShade.

- When everything is up to date, which is most starts, the game only waits
  for the check, usually a second or two.
- When lzshade has something already downloaded to install, a small window
  over the game shows its progress while the game waits; a gposingway update
  takes a few seconds. Then the result shows in the top-right corner of the
  game for a few seconds.
- Anything that still needs downloading, like a new 485 MB gposingway release,
  downloads in the background while you play and goes in at the next start.
- If the check takes more than 10 seconds (a slow network, say), the game
  carries on without waiting, and anything new goes in at the next start.
- A new ReShade `dxgi.dll`, add-on or d3dcompiler_47 takes effect from the
  next start, since the running ones are already loaded.
- d3dcompiler_47 is only repaired in the Wine prefix lzshade installed into.
  Starting the game from a different prefix (Proton's, say) leaves that one
  alone.

New shaders are unpacked into `game/.lzshade-staging` and swapped in once
they're complete, so an update that's cut short leaves the previous ones in
place.

`lzshade auto-update off` turns it off and `lzshade auto-update on` back on.
The setting is `AutoUpdate` in the `[LZSHADE]` section of `ReShade.ini`, and the
add-on's entry in ReShade's Add-ons tab has the same switch along with the last
run's result. lzshade's output goes to `ReShade.log`, and a background
download logs to `~/.local/share/lzshade/download.log`.

The add-on runs a copy of lzshade kept at `~/.local/share/lzshade/bin/lzshade`,
so rebuilding or moving the lzshade binary doesn't break it; `install` and
`update` refresh the copy. It needs ReShade 6.8 or newer.

## Shader repositories

```bash
lzshade repo add https://github.com/CeeJayDK/SweetFX
lzshade repo list
lzshade repo remove sweetfx
```

Each repo's `Shaders` and `Textures` folders go into the game folder under
`lzshade-shaders/Shaders/<name>` and `lzshade-shaders/Textures/<name>`, apart from
gposingway's `reshade-shaders`, so a gposingway update never removes them.
lzshade adds `lzshade-shaders` to ReShade's search paths in `ReShade.ini`.

lzshade follows each repo's latest commit on its default branch (`--branch`
picks another) and downloads it as a zip from GitHub, so git isn't needed.
`repo add` checks the repo has a `Shaders` folder before saving it, and
`update` and the game-start update refresh every repo. `--name` sets the
folder name, which defaults to the repo's name in lower case.

The list lives in `~/.config/lzshade/repos.json`. Repos gposingway already
bundles will show up twice in ReShade, so add the ones it doesn't have.

## Uninstalling

`lzshade uninstall` moves ReShade's files (`dxgi.dll`, `lzshade.addon64`,
`reshade-shaders`, `reshade-presets`, `lzshade-shaders`, `ReShade.ini`,
`ReShadePreset.ini`, `ReShade.log`) into
`game/.lzshade-backup/` and puts Wine's own `d3dcompiler_47.dll` back. It only
touches the game folder lzshade installed into, leaves a `dxgi.dll` that isn't
ReShade alone, and leaves a native d3dcompiler it didn't install alone.
Screenshots are never touched.

`lzshade uninstall --purge` deletes those files instead, plus every backup,
lzshade's downloads and state, and ReShade's compiled-shader cache in the
prefix. It lists everything and asks first; `--yes` skips the question.

Set `LZSHADE_DATA_DIR` (and `LZSHADE_CONFIG_DIR` for the repo list) to use
different folders, for example to try things out against a fake game folder
(`--game-path`, `--prefix`) without touching the real state.

## Build

Needs a Rust toolchain. On Arch: `sudo pacman -S rustup && rustup default stable`.

```bash
cargo build --release
./target/release/lzshade status
```

The game-start add-on is Windows code, built with the mingw-w64 cross compiler
and embedded in the binary. Without it lzshade still builds, just without the
add-on:

```bash
sudo pacman -S mingw-w64-gcc
```

`LZSHADE_ADDON_CXX` points the build at another compiler.

## How the install works

This follows the XIVLauncher developers' Linux recommendation:

- ReShade with add-on support goes in `game/` as `dxgi.dll`. XIVLauncher already
  loads it ahead of DXVK, so `WINEDLLOVERRIDES` is left alone. The version is
  the latest on reshade.me, as gposingway's own guide recommends
  (`--reshade-version` picks another). The DLL is read straight out of the
  official installer, which is a zip appended to a .NET program.
- The native `d3dcompiler_47.dll` goes in the prefix's `system32`, with Wine's
  copy backed up. It comes from Mozilla's Firefox 62.0.3 zip, the same DLL
  winetricks uses, checked against pinned SHA-256 hashes. Wine loads it without
  any override. Wine may restore its own copy when XIVLauncher updates it, so
  every run checks again.
- Shaders and presets come from gposingway's `gposingway-definitions.json`, the
  same file its Windows updater reads. Only `reshade-shaders/` and
  `reshade-presets/` are taken from the package, files it marks as deprecated
  are deleted, and an existing `ReShade.ini` is never overwritten.

Anything replaced in the game folder is moved to `game/.lzshade-backup/`
(the newest three are kept). lzshade keeps its downloads, Wine's original
d3dcompiler and its state in `~/.local/share/lzshade`.

## Layout

| Path | Contents |
|---|---|
| `crates/core` | Library: finding the game, ReShade, d3dcompiler, gposingway, repos, state |
| `crates/cli` | The `lzshade` command |
| `addon` | The game-start ReShade add-on (C++), with ReShade's API headers and Dear ImGui's header |

## Roadmap

1. CLI: install, update, uninstall and rollback for FFXIV
2. A C++ ReShade add-on with a local API for presets, techniques and uniforms
3. A Dalamud plugin: preset switching, toggles, rules for GPose, cutscenes and zones
4. A full in-game effect editor, with ReShade's own overlay kept as a fallback
5. A Tauri desktop app built on `lzshade-core`

## Credits

- [kevinlekiller/reshade-steam-proton](https://github.com/kevinlekiller/reshade-steam-proton):
  the original Linux ReShade installer this ports from
- [gposingway](https://github.com/gposingway/gposingway): the shader and preset
  pack, and its update format
- [Shadingway](https://github.com/gposingway/shadingway): ReShade add-on for FFXIV
- [ReShade](https://github.com/crosire/reshade): its add-on API headers, under
  `addon/third_party/reshade` (BSD 3-Clause)
- [Dear ImGui](https://github.com/ocornut/imgui): `imgui.h` for the add-on's
  settings and in-game messages, under `addon/third_party/imgui` (MIT)
