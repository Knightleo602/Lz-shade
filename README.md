# lzshade

A lazy ReShade and shader manager for Windows games under Wine and Proton on
Linux, and on Windows itself.

It installs the ReShade add-on build next to a game's exe, puts a native
`d3dcompiler_47.dll` into its Wine prefix on Linux, and keeps shaders up to
date: shader packs that publish releases, and shader repositories from GitHub.
A small ReShade add-on updates everything as the game starts, whichever
launcher starts it. Each game has a YAML file saying how to find it and
anything particular to it, as scripts, and each shader pack has one saying
which games it's for and how to find its releases. lzshade ships FFXIV's
game file and the [gposingway](https://github.com/gposingway/gposingway) pack
for it.
Later phases add an in-game UI through a Dalamud plugin.

## Status

`lzshade status`, `install`, `update`, `uninstall`, `game`, `repo`, `backup`
and `auto-update` work. The install and the game-start add-on have been
checked in game with FFXIV on Linux. The Windows build has been tested under
Wine, and CI runs the tests on Windows, but it hasn't been tried with a game
on a real Windows install yet (see [Windows](#windows)).

lzshade installs ReShade for 64-bit Direct3D 10, 11 and 12 games, as
`dxgi.dll`. Direct3D 9, OpenGL, Vulkan and 32-bit games aren't supported.

Prebuilt Linux and Windows binaries are on the
[releases page](https://github.com/Knightleo602/Lz-shade/releases), once there
are releases; see [Build](#build) to build it yourself.

## Games

lzshade looks after the games that have a file in `~/.config/lzshade/games/`,
one `<id>.yaml` each; the id is what `--game` (or `-g`, or `LZSHADE_GAME`)
takes. With only one game, `--game` isn't needed, and `status` and `update`
without it cover every game lzshade has installed into.

```bash
lzshade game add ffxiv                                 # the file lzshade ships for FFXIV
lzshade game add relink --steam "Granblue Fantasy"     # any Steam game under Proton
lzshade --game relink repo add CeeJayDK/SweetFX
lzshade --game relink install
lzshade game list
```

FFXIV's file ([`games/ffxiv.yaml`](games/ffxiv.yaml)) finds the game through
XIVLauncher.Core's `launcher.ini` (native, Flatpak, or through Steam with XLM)
and gets gposingway from the built-in pack. `game add --steam` finds a Steam game's folder through
Steam's library files, picks the exe that imports Direct3D 10, 11 or 12
(`--exe` picks another), and starts it on ReShade's standard effects
([crosire/reshade-shaders](https://github.com/crosire/reshade-shaders)).
ReShade goes next to the exe as `dxgi.dll`, so only Direct3D 10–12 games work
so far. Proton already prefers a native `dxgi.dll`, so no launch options are
needed. Any other game gets a file written by hand.

A game's file, with everything it can hold:

```yaml
name: Some Game
# The exe, relative to the install folder. ReShade goes next to it.
exe: Binaries/Win64/SomeGame.exe

# How to find the install folder and Wine prefix: one of these.
locate:
  steam: 123456                   # Steam's library, with Proton's prefix
  # install_dir: ~/Games/some-game   (with prefix: below)
  # script: |                        prints install_dir=... and prefix=...
  # prefix: ~/Games/some-game/pfx    overrides the prefix the others find

d3dcompiler: true    # put the native d3dcompiler_47.dll in the prefix (default)

skip_packs: [gposingway]   # packs this game shouldn't get, though they match it

repos:               # shader repositories from GitHub
  - crosire/reshade-shaders
  - url: CeeJayDK/SweetFX
    name: sweetfx    # its folder name (default: the repo's name)
    branch: master   # (default: the repo's default branch)

reshade_ini:         # ReShade.ini settings, filled in when they're missing
  GENERAL:
    PreprocessorDefinitions: RESHADE_DEPTH_INPUT_IS_REVERSED=1

hooks:               # scripts, run in the game folder (sh -c; PowerShell on Windows)
  before_update: ...    # before an install or update changes files; failing stops it
  after_update: ...     # after it has
  on_launch: ...        # each game start, before ReShade loads shaders
  after_uninstall: ...

shell: [bash, -c]    # what runs the scripts, the script going last
```

Unknown keys are refused, so a typo is reported with its line rather than
ignored. Hooks get `LZSHADE_GAME`, `LZSHADE_GAME_NAME`, `LZSHADE_GAME_DIR`,
`LZSHADE_PREFIX` (on Linux) and `LZSHADE_HOOK` in their environment, and `after_update`
and `on_launch` also `LZSHADE_UPDATED`, what that run changed
(`addon,pack:gposingway,repo:sweetfx,reshade,d3dcompiler,reshade.ini`). The
game waits for `on_launch`, and its output goes to `ReShade.log`. ReShade has
read `ReShade.ini` by the time `on_launch` runs, so `reshade_ini` settings are
filled in by `install` and `update` instead.

### Packs

A shader pack that publishes releases as zips has a file of its own, apart
from the games, saying which games it's for; every game it matches gets it,
however that game was added. lzshade ships the
[gposingway](https://github.com/gposingway/gposingway) pack
([`packs/gposingway.yaml`](packs/gposingway.yaml)), which matches FFXIV by
its exe (`ffxiv_dx11.exe`) or its Steam app id, so `game add ffxiv` and
`game add ff14 --steam 39210` both get it. Your own packs go in
`~/.config/lzshade/packs/<name>.yaml`; one named like a built-in pack
replaces it. A game's file turns a pack off with `skip_packs`.

```yaml
# ~/.config/lzshade/packs/somepack.yaml
games:                       # which games get it: any that matches one of these
  exe: [SomeGame.exe]        # the game's exe name, ignoring case
  steam: [123456]            # its Steam app id
  id: [somegame]             # a game's id in lzshade
check: |                     # prints the latest release (see below)
  echo version=1.2
  echo url=https://example.com/somepack-1.2.zip
folders: [reshade-shaders]   # folders at the top of the zip, replaced whole
if_missing: [ReShade.ini]    # files put in only when the game has none
backup: []                   # folders holding your own edits, kept whole in a
                             # backup when replaced (default: all of them)
search_paths:                # where ReShade should look, added to ReShade.ini
  effects: ['.\reshade-shaders\Shaders\**']
  textures: ['.\reshade-shaders\Textures\**']
shell: [bash, -c]            # what runs `check` (default: sh -c; PowerShell on Windows)
```

A pack file you've broken doesn't stop anything: it's reported by `status` and
`update` and left out, along with the built-in pack of the same name.

lzshade doesn't know any pack itself. The `check` script finds the latest
release and prints `version=<version>` and `url=<zip url>`, plus a
`remove=<path>` line for each file in the zip that shouldn't go in (a pack's
retired files, say). lzshade runs it on every check, compares the version with
the one it installed, and does the rest: it downloads each version once into
its cache, replaces the pack's folders through a staging folder with a
backup, records the version, and at game start leaves a download it doesn't
have yet to the background. Check scripts run in the game folder with the
same environment as hooks, but with the pack's own shell.

The gposingway pack's script reads `gposingway-definitions.json` from
gposingway's latest release, the file gposingway's own updater reads, for the
version, the zip and the files it has retired (with `curl` and `sed` on
Linux, and PowerShell on Windows).

Each game has its own install record and backup of Wine's `d3dcompiler_47.dll`.
The add-on works out which game it's in from its folder, so updating as the
game starts works the same way for every game. `lzshade game remove <id>`
deletes a game's file once it's uninstalled. Settings from older lzshade
versions (`games.json`, `repos.json`) are copied into game files the first
time, and left in place for the older copy of lzshade the add-on may still run.
A game file's old `gposingway: true` is dropped the first time it's read,
since the built-in pack finds FFXIV by itself, and `gposingway: false`
becomes `skip_packs: [gposingway]`.

## Windows

lzshade builds and runs on Windows too, with the same commands and game
files. What differs:

- There's no Wine prefix, so there's no d3dcompiler_47 step: Windows ships
  that DLL itself. `--prefix` and `locate: prefix` aren't used.
- Game and pack files live in `%APPDATA%\lzshade\games\` and
  `%APPDATA%\lzshade\packs\`; downloads, state and the
  copy of lzshade the add-on runs in `%LOCALAPPDATA%\lzshade\`.
- Steam is found through the registry (or `C:\Program Files (x86)\Steam`).
- Scripts (`locate` and hooks) run with Windows PowerShell; a game file's
  `shell:` picks another, like `[cmd, /C]`. FFXIV's file
  ([`games/windows/ffxiv.yaml`](games/windows/ffxiv.yaml)) looks for the game
  in XIVLauncher's config, then where the official installer and Steam put it.
- The add-on starts `lzshade.exe` directly, with pipes for its output and no
  console window, and holds ReShade's first shader load the same way. It
  tells the two apart by `[LZSHADE] Command` in ReShade.ini: a Linux path
  (`/...`) goes through Wine, anything else is a Windows program.

The Windows build has been tested by running it under Wine: install, update,
the hooks, the running-game check, and the add-on starting `lzshade.exe` at
game start, installing and holding shader loading, with a background download
not holding the game. Not yet tried on real Windows: the PowerShell scripts
(including FFXIV's), finding Steam through the registry, and a real game.

### macOS

There's no macOS build. Windows games run on a Mac through Wine-based layers
(CrossOver, Whisky, Apple's Game Porting Toolkit), so the Windows
`lzshade.exe` could run inside the game's bottle the way it runs under Wine
here, with game files using `locate: install_dir`. ReShade itself only works
well where the layer translates Direct3D through DXVK and MoltenVK rather
than D3DMetal. None of this has been tried.

## Updating

`lzshade update` checks reshade.me, each pack and each repo for new versions and installs
whatever is newer. It also puts back anything that has gone missing since the
install: the native `d3dcompiler_47.dll` when Wine has restored its own copy,
`dxgi.dll`, the shader and preset folders, and `ReShade.ini`. Nothing is
downloaded when everything is current.

`lzshade update --check` only lists what's out of date, and works while the
game is running. A real update waits until the game is closed.

`lzshade install --reshade-version 6.8.0` pins ReShade to that version and
updates keep it there. Running `lzshade install` without a version goes back to
the latest. The add-on needs ReShade 6.8 or newer, so an older version is
refused while updates at game start are on (`lzshade auto-update off` first).

`lzshade update --download-only` fetches what's out of date without installing
it, so the next update is quick.

### Updating as the game starts

`lzshade install` also puts `lzshade.addon64`, a small ReShade add-on, in the
game folder. ReShade loads it however the game was started (XIVLauncher, Steam,
the official launcher). It runs lzshade as the game starts and holds ReShade
back from loading any shaders until lzshade is done, so nothing reads the
shader folders while they change and the shaders that load are the updated
ones. lzshade installs its own add-on first, then the packs and the extra
repos, then ReShade.

- When everything is up to date, which is most starts, the game only waits
  for the check, usually a second or two.
- When lzshade has something already downloaded to install, a small window
  over the game shows its progress while the game waits; a gposingway update
  (FFXIV's pack) takes a few seconds. Then the result shows in the top-right corner of the
  game for a few seconds.
- Anything that still needs downloading, like a new 485 MB gposingway release,
  downloads in the background while you play and goes in at the next start.
- If the check takes more than 10 seconds (a slow network, say), the game
  carries on without waiting, and anything new goes in at the next start.
- A new ReShade `dxgi.dll`, add-on or d3dcompiler_47 takes effect from the
  next start, since the running ones are already loaded.
- d3dcompiler_47 is only repaired in the Wine prefix lzshade installed into.
  Starting the game from a different prefix (FFXIV through Proton instead of
  XIVLauncher, say) leaves that one alone.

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
packs' folders (like gposingway's `reshade-shaders`), so a pack update never
removes them.
lzshade adds `lzshade-shaders` to ReShade's search paths in `ReShade.ini`.

lzshade follows each repo's latest commit on its default branch (`--branch`
picks another) and downloads it as a zip from GitHub, so git isn't needed.
`repo add` checks the repo has a `Shaders` folder before saving it, and
`update` and the game-start update refresh every repo. `--name` sets the
folder name, which defaults to the repo's name in lower case.

The repo commands work on one game's list (`--game` picks which), the
`repos:` list in its file; they rewrite only that list, so comments elsewhere
in the file stay. Repos a pack already bundles (gposingway bundles many) will
show up twice in ReShade, so add the ones it doesn't have.

## Backups

Each install, update or uninstall that replaces something keeps a backup in
the game folder's `.lzshade-backup` (the newest three). It holds what can't
simply be downloaded again: ReShade's `dxgi.dll`, a pack's folders that hold
your own edits (gposingway's presets, for instance), and any files you added
to a pack's other folders. The rest of a replaced pack is just deleted,
since the zip has it all.

```bash
lzshade backup list              # what each backup holds, and its size
lzshade backup restore           # put the newest back (or name one)
lzshade backup clear             # delete them all (asks first)
```

Restoring a backup first backs up whatever it replaces, so `backup restore`
again puts that back (files it merged in where there were none stay). Afterwards `lzshade update` brings ReShade and the shaders
back up to date around the restored files.

## Uninstalling

`lzshade uninstall` moves ReShade's files (`dxgi.dll`, `lzshade.addon64`,
`lzshade-shaders`, `ReShade.ini`, `ReShadePreset.ini`, `ReShade.log`, and
each pack's folders and files) into
`game/.lzshade-backup/` and puts Wine's own `d3dcompiler_47.dll` back. It only
touches the game folder lzshade installed into, leaves a `dxgi.dll` that isn't
ReShade alone, and leaves a native d3dcompiler it didn't install alone.
Screenshots are never touched. The game's `after_uninstall` hook runs last.

`lzshade uninstall --purge` deletes those files instead, plus every backup,
ReShade's compiled-shader cache in the prefix and, once no other game has an
install, lzshade's downloads and state. In lzshade's data folder it only
deletes what lzshade made, keeping a `bin`, `cache` or `backups` folder that
holds anything else. It lists everything and asks first; `--yes` skips the
question.

Set `LZSHADE_DATA_DIR` (and `LZSHADE_CONFIG_DIR` for the game files) to use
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

The Windows build cross-compiles from Linux with the same mingw-w64:

```bash
rustup target add x86_64-pc-windows-gnu
cargo build --release --target x86_64-pc-windows-gnu
# target/x86_64-pc-windows-gnu/release/lzshade.exe
```

On Windows itself, `cargo build --release` works with Rust's own toolchain;
the add-on needs MSYS2's mingw-w64 g++, with `LZSHADE_ADDON_CXX` pointing at
it if it isn't called `x86_64-w64-mingw32-g++`.

Release builds are tuned for size and speed in the workspace `Cargo.toml`:
link-time optimization across all crates, one codegen unit, stripped symbols,
and `panic = "abort"`. The add-on is built with `-ffunction-sections
-fdata-sections -Wl,--gc-sections`, so unused code is dropped from it and
from the static C++ runtime.

## Testing

`cargo test` runs the unit tests. `cargo test -- --ignored` also runs the
built-in packs' check scripts for real, which needs the network.

`addon/tests/run.sh` tests the add-on under Wine: it builds a stand-in
ReShade and a stand-in game, installs lzshade into a throwaway game folder
and prefix, and checks that at game start an update goes in before ReShade
loads shaders, and that a failed one lets the game go. It needs Wine, the
mingw-w64 compiler and the network (`WINE=` picks the wine binary).

```bash
cargo build && addon/tests/run.sh
```

CI runs the tests and clippy on Linux and Windows on every push. Pushing a
version tag (`v0.2.0`, matching `Cargo.toml`) builds a static Linux binary and
a Windows one, and publishes them with checksums as a GitHub release.

## How the install works

This follows the XIVLauncher developers' Linux recommendation for FFXIV, and
works the same for other games:

- ReShade with add-on support goes next to the game's exe as `dxgi.dll`.
  XIVLauncher and Proton already load it ahead of DXVK, so `WINEDLLOVERRIDES`
  is left alone. The version is
  the latest on reshade.me, as gposingway's own guide recommends
  (`--reshade-version` picks another). The DLL is read straight out of the
  official installer, which is a zip appended to a .NET program.
- The native `d3dcompiler_47.dll` goes in the prefix's `system32`, with Wine's
  copy backed up. It comes from Mozilla's Firefox 62.0.3 zip, the same DLL
  winetricks uses, checked against pinned SHA-256 hashes. Wine loads it without
  any override. Wine may restore its own copy when the launcher or Proton
  updates it, so every run checks again.
- Shaders and presets come from the game's packs and repos. For FFXIV that's
  gposingway: only `reshade-shaders/` and `reshade-presets/` are taken from
  its zip, files it has retired are left out, and an existing `ReShade.ini` is
  never overwritten.

What an update replaces is backed up as [Backups](#backups) describes.
lzshade keeps its downloads (the current version of each, and any version a
game still has pinned), Wine's original d3dcompiler for each game and its
state in `~/.local/share/lzshade`.

## Layout

| Path | Contents |
|---|---|
| `games` | Game files lzshade ships (`ffxiv.yaml`, and `windows/ffxiv.yaml` for Windows), embedded in the binary |
| `packs` | Shader packs lzshade ships (`gposingway.yaml`, and `windows/gposingway.yaml` for Windows), embedded in the binary |
| `crates/core` | Library: game files and hooks, finding games, ReShade, d3dcompiler, packs, repos, state; `platform/` holds what differs between Linux and Windows |
| `crates/cli` | The `lzshade` command: `commands/` (one module per subcommand), `launch.rs` (the game-start update), `background.rs`, `output.rs` |
| `addon` | The game-start ReShade add-on (C++), with ReShade's API headers and Dear ImGui's header; `addon/tests` has a stand-in ReShade and game to test it under Wine |
| `.github/workflows` | CI (fmt, clippy and tests on Linux and Windows) and releases |

## Roadmap

1. CLI: install, update, uninstall and backups, per game
2. A C++ ReShade add-on with a local API for presets, techniques and uniforms
3. A Dalamud plugin: preset switching, toggles, rules for GPose, cutscenes and zones
4. A full in-game effect editor, with ReShade's own overlay kept as a fallback
5. A Tauri desktop app built on `lzshade-core`

## License

lzshade is licensed under either of the [MIT license](LICENSE-MIT) or the
[Apache License, Version 2.0](LICENSE-APACHE), at your option. ReShade's
headers (BSD 3-Clause) and Dear ImGui's (MIT) keep their own licenses, in
`addon/third_party`.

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
