# lzshade

A lazy ReShade and shader manager for Final Fantasy XIV on Linux.

It installs the ReShade add-on build into an XIVLauncher.Core game, puts a native
`d3dcompiler_47.dll` into the Wine prefix, and keeps the
[gposingway](https://github.com/gposingway/gposingway) shader and preset pack up
to date. Later phases add an in-game UI through a Dalamud plugin.

## Status

`lzshade status` and `lzshade install` work. Running `install` again only
replaces what's out of date, so it doubles as an update for now. `update` and
`uninstall` don't exist yet.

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
