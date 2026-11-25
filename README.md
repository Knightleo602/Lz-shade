# lzshade

A lazy ReShade and shader manager for Final Fantasy XIV on Linux.

It installs the ReShade add-on build into an XIVLauncher.Core game, puts a native
`d3dcompiler_47.dll` into the Wine prefix, and keeps the
[gposingway](https://github.com/gposingway/gposingway) shader and preset pack up
to date. Later phases add an in-game UI through a Dalamud plugin.

## Status

`lzshade status`, `install`, `update` and `uninstall` work, and the install has
been checked in game.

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

## Uninstalling

`lzshade uninstall` moves ReShade's files (`dxgi.dll`, `reshade-shaders`,
`reshade-presets`, `ReShade.ini`, `ReShadePreset.ini`, `ReShade.log`) into
`game/.lzshade-backup/` and puts Wine's own `d3dcompiler_47.dll` back. It only
touches the game folder lzshade installed into, leaves a `dxgi.dll` that isn't
ReShade alone, and leaves a native d3dcompiler it didn't install alone.
Screenshots are never touched.

`lzshade uninstall --purge` deletes those files instead, plus every backup,
lzshade's downloads and state, and ReShade's compiled-shader cache in the
prefix. It lists everything and asks first; `--yes` skips the question.

Set `LZSHADE_DATA_DIR` to use a different data folder, for example to try
things out against a fake game folder (`--game-path`, `--prefix`) without
touching the real state.

## Build

Needs a Rust toolchain. On Arch: `sudo pacman -S rustup && rustup default stable`.

```bash
cargo build --release
./target/release/lzshade status
```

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
| `crates/core` | Library: finding the game, ReShade, d3dcompiler, gposingway, state |
| `crates/cli` | The `lzshade` command |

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
