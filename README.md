# lzshade

A lazy ReShade and shader manager for Windows games, under Wine or Proton on
Linux and natively on Windows.

- Installs ReShade (the add-on build) next to the game's exe, for Direct3D
  9 to 12 and OpenGL games, 32 or 64-bit.
- On Linux, puts Microsoft's `d3dcompiler_47.dll` into the game's Wine prefix.
- Keeps shaders current: release-based shader packs (like
  [gposingway](https://github.com/gposingway/gposingway)) and any GitHub
  shader repository.
- Updates everything as the game starts, through a small ReShade add-on,
  whichever launcher starts the game.

Each game is described by a YAML file, so supporting a new game means writing
a file, not changing lzshade. A ready-made game file and pack ship with it
as starting points (see [Ready-made files](#ready-made-files)).

## Status

| | |
|---|---|
| Commands | `status`, `install`, `update`, `uninstall`, `game`, `repo`, `backup`, `auto-update` |
| Graphics APIs | Direct3D 9, 10, 11 and 12 and OpenGL, 32 and 64-bit. Not Vulkan ([details](#graphics-apis)). |
| Linux | Tested in a real game, including the game-start update. |
| Windows | Built and tested under Wine and in CI. Not yet tried with a game on real Windows ([details](#windows)). |

Prebuilt Linux and Windows binaries are on the
[releases page](https://github.com/Knightleo602/Lz-shade/releases). To build
it yourself, see [Build](#build).

## Quick start

```bash
# A Steam game (on Linux, running under Proton)
lzshade game add --steam "<name or app id>"
lzshade install

# A game in any folder, like one in a Lutris or Bottles prefix
lzshade game add mygame --game-path /path/to/game
lzshade --game mygame install

# A game lzshade has a ready-made file for, by its id
lzshade game add ffxiv
```

After that, starting the game is enough: the add-on checks for updates each
time.

## Commands

| Command | What it does |
|---|---|
| `lzshade status [--json]` | Shows what's installed and what's missing |
| `lzshade install [--force] [--reshade-version V]` | Installs ReShade, d3dcompiler_47 and the shaders |
| `lzshade update` | Installs anything newer and repairs anything missing |
| `lzshade update --check` | Lists what's out of date without changing anything |
| `lzshade update --download-only` | Downloads what's out of date so the next update is quick |
| `lzshade auto-update [on\|off]` | Turns the game-start update on or off, or shows its state |
| `lzshade game add\|remove\|list` | Manages the games lzshade looks after |
| `lzshade repo add\|remove\|list` | Manages a game's extra GitHub shader repositories |
| `lzshade backup list\|restore\|clear` | Manages the backups of replaced files |
| `lzshade uninstall [--purge] [--yes]` | Removes what lzshade installed |

Options for any command:

| Option | Meaning |
|---|---|
| `-g, --game <id>` (or `LZSHADE_GAME`) | Which game. Not needed with only one game. Without it, `status` and `update` cover every installed game. |
| `--game-path <path>` | Use this game folder instead of the one the game's file finds (with `game add`: where the new game is) |
| `--prefix <path>` | Use this Wine prefix instead of the one the game's file finds |

## Games

Each game has one file, `<id>.yaml`, in lzshade's games folder
(`~/.config/lzshade/games/` on Linux). The id is the file name and what
`--game` takes.

`game add` takes an id, a place, or both:

| To add | Command |
|---|---|
| A Steam game | `lzshade game add [<id>] --steam <app id or name>` |
| A game in a folder | `lzshade game add [<id>] --game-path <folder> [--prefix <folder>]` |
| A game with a ready-made file | `lzshade game add <id>` |
| A ready-made file, at your own place | `lzshade game add <id> --game-path <folder>` (or `--steam <app>`) |

- **An id** of a [ready-made file](#ready-made-files) uses that file, which
  knows the game: its exe, its packs, and how to find it (usually through
  its launcher's settings).
- **A place** says where the game is. `--steam` finds it through Steam's
  library files. `--game-path` takes the install folder or the folder holding
  the exe. On Linux the Wine prefix comes from `--prefix`, or from the folder
  itself when the game sits inside a prefix's `drive_c` (Lutris, Bottles,
  Proton).
- **Both** use the ready-made file with your place: it's written into this
  system's block (`linux:` or `windows:`), and the rest of the file, the other
  system's block included, stays as it is.
- **The id is optional** with a place: without one, it's made from the game's
  name (`Some Game: Remastered` becomes `some-game-remastered`). Give one to
  pick a shorter name.

Without a ready-made file, lzshade picks the exe that imports Direct3D 9 to
12 or OpenGL, skipping launchers, updaters and crash reporters (`--exe` picks
another; `--name` sets the name; `--api` and `--bits` write the graphics API
and bitness into the file). The game starts on the shader packs that suit it
(see [Shader packs](#shader-packs)), or on ReShade's standard effects
([crosire/reshade-shaders](https://github.com/crosire/reshade-shaders)) if
none do. Some games need a Wine launch option, which `install` and `status`
show ([Graphics APIs](#graphics-apis)).

`lzshade game remove <id>` deletes a game's file once it's uninstalled.

### Ready-made files

lzshade ships these, built into the binary. They're ordinary game and pack
files, and good examples to copy from when writing your own.

| File | For | What it does |
|---|---|---|
| [`games/ffxiv.yaml`](games/ffxiv.yaml) | Final Fantasy XIV | Tries XIVLauncher (on Linux, XIVLauncher.Core native, Flatpak, or Steam Flatpak with XLM), then Steam (full game `39210` or Free Trial `312060`, across all Steam libraries), then the official standalone installer (Lutris, Bottles, Heroic, Wine, or non-Steam Proton prefixes on Linux; Uninstall registry or Program Files on Windows); gets the gposingway pack |
| [`packs/gposingway.yaml`](packs/gposingway.yaml) | [gposingway](https://github.com/gposingway/gposingway) | Installs and updates gposingway's shaders and presets from its releases; suggested for games whose exe is `ffxiv_dx11.exe` or Steam app 39210 / 312060 |

`game add` copies a game file into your games folder, so you edit the copy.
A pack file of your own with a built-in pack's name replaces that pack.

### Game file reference

```yaml
name: Some Game
exe: Binaries/Win64/SomeGame.exe  # relative to the install folder; ReShade goes next to it
api: dxgi                         # dxgi (Direct3D 10-12), d3d9, opengl, vulkan
bits: 64                          # 32 or 64 (defaults: see Graphics APIs)

locate:                           # one of steam, install_dir, script, or a YAML list tried in order
  steam: 123456                   # Steam library, with Proton's prefix
  # install_dir: ~/Games/some-game  (needs prefix on Linux)
  # script: |                       must print install_dir=... and prefix=...
  # prefix: ~/Games/some-game/pfx   overrides the prefix found by the others

d3dcompiler: true                 # Linux only: native d3dcompiler_47.dll in the
                                  # Wine prefix (default)
packs: [somepack]                 # shader packs this game gets, by name

repos:                            # GitHub shader repositories
  - crosire/reshade-shaders
  - url: CeeJayDK/SweetFX
    name: sweetfx                 # folder name (default: repo name, lower case)
    branch: master                # (default: the repo's default branch)

reshade_ini:                      # ReShade.ini settings, added when missing
  GENERAL:
    PreprocessorDefinitions: RESHADE_DEPTH_INPUT_IS_REVERSED=1

hooks:                            # scripts, run in the game folder
  before_update: ...              # before files change; a failure stops the update
  after_update: ...               # after files changed
  on_launch: ...                  # each game start, before ReShade loads shaders
  after_uninstall: ...

shell: [bash, -c]                 # runs the scripts, script last
                                  # (default: sh -c; PowerShell on Windows)

linux: ...                        # overrides for Linux (see below)
windows: ...                      # overrides for Windows
```

Unknown keys are errors, reported with their line, so typos don't go
unnoticed.

### Per-system settings

One file can serve both Linux and Windows. Put what's shared at the top, and
only what differs in a `linux:` or `windows:` block. A block takes the same
keys as the top of the file, and on that system its values win:

| Key | How a block's value combines with the top-level one |
|---|---|
| `hooks`, `reshade_ini` | Merged key by key: the block replaces only the hooks or settings it names |
| `locate` | A block that sets a way of finding the game (`steam`, `install_dir`, `script`) replaces the whole `locate`, its `prefix` included; a block that sets only `prefix` changes just that |
| Everything else (`name`, `exe`, `packs`, `repos`, `shell`, ...) | Replaced whole; lists are not combined |

```yaml
name: Some Game
exe: Binaries/Win64/SomeGame.exe
locate:
  steam: 123456
hooks:
  after_update: ./notify.sh

linux:
  hooks:
    on_launch: ./linux-only.sh    # after_update still applies
windows:
  shell: [cmd, /C]
  hooks:
    after_update: notify.cmd      # replaces ./notify.sh on Windows
```

Each system only reads its own block, but unknown keys are reported in
both. `lzshade repo add` and `repo remove` edit the top-level `repos:` list;
if this system's block has its own `repos:`, edit that one by hand.

### Graphics APIs

ReShade goes next to the game's exe under the name of the system DLL it
stands in for, as its 32 or 64-bit build:

| `api:` | ReShade's DLL | d3dcompiler_47 (Linux) | Wine launch option (Linux) |
|---|---|---|---|
| `dxgi` (Direct3D 10–12) | `dxgi.dll` | Needed | None: DXVK has Wine load it |
| `d3d9` (Direct3D 9) | `d3d9.dll` | Needed | None under Proton; elsewhere `d3d9=n,b` |
| `opengl` | `opengl32.dll` | Not needed | `opengl32=n,b` |
| `vulkan` | Not supported | | |

- **Which API and bitness.** The game file's `api:` and `bits:` come first,
  then what lzshade installed into that game folder before, so an install
  never switches by itself. Otherwise the exe decides: its header says 32 or
  64-bit, and the DLLs it imports say the API. An exe that imports none is
  taken as Direct3D 10–12, and `install` and `status` say so. Setting `api:`
  for an installed game moves ReShade at the next update, and its old DLL
  goes into the backup.
- **32-bit games** get `ReShade32.dll` and `lzshade.addon32`. Under Wine,
  Direct3D needs Microsoft's 32-bit `d3dcompiler_47.dll` in the prefix's
  `syswow64` (`system32` in a 32-bit prefix), which lzshade doesn't install
  yet: `winetricks d3dcompiler_47` or, for a Proton game,
  `protontricks <app id> d3dcompiler_47` puts it there. Until then `install`
  stops and says so, unless the file has `d3dcompiler: false`; updates carry
  on without it and say so.
- **Wine launch options.** Without an override, Wine loads its own
  `d3d9.dll` and `opengl32.dll` instead of the game folder's. lzshade doesn't
  edit the prefix's registry. `install`, `update` and `status` show the
  option to add, such as `WINEDLLOVERRIDES="opengl32=n,b" %command%` in
  Steam's launch options. None is shown when the prefix already prefers the
  native DLL (`winecfg`'s Libraries tab, for the game's exe or for all), or
  for `d3d9.dll` under Proton, which sets DXVK's d3d9 native.
- **Another mod's DLL.** If the game folder has a DLL under ReShade's name
  that isn't ReShade, `install` leaves it alone and stops. `install --force`
  moves it into the backup and puts ReShade in its place.
- **Vulkan** isn't supported. ReShade hooks Vulkan through a Vulkan layer
  registered in the Windows registry. Under Wine and Proton the game's Vulkan
  calls go to Linux's own Vulkan loader, which doesn't load Windows layers;
  [vkBasalt](https://github.com/DadSchoorse/vkBasalt) is the Linux
  alternative. On Windows the layer would load into every Vulkan program, so
  lzshade leaves it to ReShade's own installer.

### Hooks

Hooks run in the game folder with these environment variables:

| Variable | Value |
|---|---|
| `LZSHADE_GAME` | The game's id |
| `LZSHADE_GAME_NAME` | Its name |
| `LZSHADE_GAME_DIR` | The folder ReShade is in |
| `LZSHADE_PREFIX` | The Wine prefix (Linux only) |
| `LZSHADE_HOOK` | Which hook is running |
| `LZSHADE_UPDATED` | `after_update` and `on_launch` only: what changed, comma-separated, from `addon`, `pack:<name>`, `repo:<name>`, `reshade`, `d3dcompiler`, `reshade.ini` |

The game waits for `on_launch`, and its output goes to `ReShade.log`.
ReShade has already read `ReShade.ini` by then, so `reshade_ini` settings
are applied by `install` and `update`, not at game start.

## Shader packs

A pack is a shader collection that publishes releases as zips, described by
a file of its own. A game gets the packs its file lists in `packs:`, and no
others.

- **Built in:** see [Ready-made files](#ready-made-files).
- **Your own:** `~/.config/lzshade/packs/<name>.yaml`. A file named like a
  built-in pack replaces it.
- **Suggestions:** a pack's `games:` says which games it suits, by exe name,
  Steam app id or game id. `lzshade game add` lists it in the new file of a
  game that matches. After that, the game's `packs:` list is all that counts.

A listed pack that can't be used (its file doesn't parse, or no pack has that
name) is reported by `status` and `update` and left out. A broken file also
hides a built-in pack of the same name, rather than quietly standing in for it.

### Pack file reference

```yaml
games:                        # games it suits, for `game add` (optional)
  exe: [SomeGame.exe]         # exe name, ignoring case
  steam: [123456]             # Steam app id
  id: [somegame]              # lzshade game id
check: |                      # prints the latest release (see below)
  echo version=1.2
  echo url=https://example.com/somepack-1.2.zip
folders: [reshade-shaders]    # top-level zip folders, replaced whole
if_missing: [ReShade.ini]     # files added only when the game has none
backup: []                    # folders with your own edits, backed up whole
                              # when replaced (default: all of them)
search_paths:                 # added to ReShade.ini
  effects: ['.\reshade-shaders\Shaders\**']
  textures: ['.\reshade-shaders\Textures\**']
shell: [bash, -c]             # runs `check` (default: sh -c; PowerShell on Windows)

linux: ...                    # overrides for Linux
windows: ...                  # overrides for Windows
```

Pack files take `linux:` and `windows:` blocks the same way game files do.
`games` and `search_paths` merge list by list; everything else is replaced
whole. A pack that works on both systems usually keeps its shared settings at
the top and a `check` script in each block: shell on Linux, PowerShell on
Windows.

### The check script

lzshade knows nothing about any pack. The `check` script finds the latest
release and prints:

| Line | Meaning |
|---|---|
| `version=<version>` | The release's version (letters, digits, `. - _ +`) |
| `url=<zip url>` | Where to download it; must be `https://` |
| `remove=<path>` | A file in the zip to leave out, such as a retired shader (repeatable) |

It runs on every check, in the game folder, with the pack's own shell and
the same game variables as hooks (`LZSHADE_GAME`, `LZSHADE_GAME_NAME`,
`LZSHADE_GAME_DIR`, `LZSHADE_PREFIX`). A script still running after 60 seconds is
stopped.

lzshade does the rest. It downloads each version once into its cache, swaps
the pack's folders in through a staging folder with a backup, and records
the version. At game start, a download it doesn't have yet goes to the
background.

[`packs/gposingway.yaml`](packs/gposingway.yaml) is a complete example: its
script reads a release's definitions file with `curl` and `sed` on Linux, and
PowerShell on Windows.

## Shader repositories

```bash
lzshade repo add https://github.com/CeeJayDK/SweetFX   # or just CeeJayDK/SweetFX
lzshade repo list
lzshade repo remove sweetfx
```

- Each repo's `Shaders` and `Textures` folders go into
  `lzshade-shaders/Shaders/<name>` and `lzshade-shaders/Textures/<name>` in
  the game folder. A `ComputeShaders` folder next to its `Shaders` goes into
  `lzshade-shaders/ComputeShaders/<name>`. They're kept apart from packs'
  folders, so a pack update never removes them.
- lzshade adds `lzshade-shaders` to ReShade's search paths. Compute shaders
  get their own path, added only where ReShade runs them: not for Direct3D 9
  games. Direct3D 10 can't run them either, but lzshade can't tell it apart
  from 11 and 12, so a Direct3D 10 game lists them as failing.
- It follows the latest commit on the default branch (`--branch` picks
  another) and downloads it as a zip, so git isn't needed.
- `repo add` checks that the repo has a `Shaders` folder before saving it.
  `--name` sets the folder name.
- Repos are stored in the game's `repos:` list. The repo commands rewrite only
  that list, so comments elsewhere in the file stay.

Packs often bundle popular repos. Adding one of those again makes its effects
show up twice in ReShade.

## Updating

`lzshade update` checks reshade.me, each pack and each repo, and installs
whatever is newer. It also repairs anything that went missing since the
install: ReShade's DLL, each pack's folders and files, `ReShade.ini`, and the
native `d3dcompiler_47.dll` when Wine has put its own copy back. Nothing is
downloaded when everything is current.

- `update --check` changes nothing and works while the game is running.
  A real update refuses to run while the game is running.
- `update --download-only` fetches updates without installing them.
- `install` and `update` wait for a background download to finish first.

### Pinning ReShade

`lzshade install --reshade-version 6.8.0` pins ReShade, and updates keep that
version. `lzshade install` without a version goes back to the latest. The
add-on needs ReShade 6.8 or newer, so an older version is refused while the
game-start update is on (`lzshade auto-update off` first).

### Updating at game start

`lzshade install` puts lzshade's add-on in the game folder: `lzshade.addon64`,
or `lzshade.addon32` for a 32-bit game. ReShade loads it however the game is
started. The add-on runs lzshade and holds ReShade back
from loading shaders until lzshade is done, so nothing reads the shader
folders while they change. lzshade installs its own add-on first, then packs,
then repos, then ReShade.

| Situation | What happens |
|---|---|
| Everything is current (most starts) | The game waits for the check, usually a second or two |
| An update is already downloaded | A progress window shows while it installs (seconds); the result appears in the top-right corner |
| An update needs downloading | It downloads in the background and goes in at the next start |
| The check takes over 10 seconds | The game carries on; anything new goes in at the next start |
| A new ReShade DLL, add-on or d3dcompiler_47 | Takes effect at the next start, since the running ones are loaded |

- New shaders are unpacked into `.lzshade-staging` in the game folder and
  swapped in once complete, so an interrupted update leaves the old ones.
- d3dcompiler_47 is only repaired in the prefix lzshade installed into.
  Starting the game from another prefix (through Proton instead of a
  launcher's own Wine, say) leaves that prefix alone.
- `lzshade auto-update off|on` switches it. The setting is `AutoUpdate` in
  the `[LZSHADE]` section of `ReShade.ini`, and ReShade's Add-ons tab has the
  same switch plus the last run's result.
- lzshade's output goes to `ReShade.log`. A background download logs to
  `download.log` in lzshade's data folder.
- The add-on runs a copy of lzshade kept in the data folder
  (`~/.local/share/lzshade/bin/lzshade`), so rebuilding or moving lzshade
  doesn't break it. `install` and `update` refresh the copy.

## Backups

Each install, update or uninstall that replaces something saves a backup in
the game folder's `.lzshade-backup` (the newest three are kept). A backup
holds only what can't be downloaded again:

- ReShade's DLL, and a DLL of the same name it replaced
- a pack's folders that hold your own edits (a presets folder, say)
- files you added to a pack's other folders

```bash
lzshade backup list              # contents and size of each backup
lzshade backup restore [name]    # put one back (default: the newest)
lzshade backup clear             # delete them all (asks first)
```

A restore backs up whatever it replaces first, so restoring again undoes it.
Files it merged into folders where nothing was replaced stay. Run
`lzshade update` afterwards to bring the rest up to date.

## Uninstalling

`lzshade uninstall`:

- moves ReShade's files into `.lzshade-backup`: its DLL (under the name it
  was installed as), lzshade's add-on, `lzshade-shaders`, `ReShade.ini`,
  `ReShadePreset.ini`, `ReShade.log`, and each pack's folders and files
- puts Wine's own `d3dcompiler_47.dll` back
- runs the game's `after_uninstall` hook last

It only touches the game folder lzshade installed into. It leaves alone a
DLL under ReShade's name that isn't ReShade, a native d3dcompiler lzshade
didn't install, and screenshots.

`lzshade uninstall --purge` deletes those files instead, along with every
backup and ReShade's compiled-shader cache in the prefix. Once no other game
has an install, it also deletes lzshade's downloads and state, keeping any
`bin`, `cache` or `backups` folder in the data folder that holds files
lzshade didn't make. It lists everything and asks first; `--yes` skips the
question.

## Where files live

| What | Linux | Windows |
|---|---|---|
| Game files | `~/.config/lzshade/games/` | `%APPDATA%\lzshade\games\` |
| Pack files | `~/.config/lzshade/packs/` | `%APPDATA%\lzshade\packs\` |
| Downloads, state, the add-on's lzshade copy, `download.log` | `~/.local/share/lzshade/` | `%LOCALAPPDATA%\lzshade\` |
| Backups | `<game folder>/.lzshade-backup/` | same |

`LZSHADE_CONFIG_DIR` and `LZSHADE_DATA_DIR` override the first three rows,
for example to try things against a fake game folder (`--game-path`,
`--prefix`) without touching your real setup. A purge only deletes the files
lzshade created there, and removes the folder only if it ends up empty.

## Windows

lzshade runs on Windows with the same commands and game files; a file's
`windows:` block holds whatever differs ([per-system settings](#per-system-settings)).
What else differs:

- No Wine prefix, so no d3dcompiler_47 step (Windows ships the DLL).
  `--prefix` and `locate: prefix` aren't used.
- A game loads ReShade's DLL from its own folder first, so no launch options
  are needed. Vulkan isn't supported ([Graphics APIs](#graphics-apis)).
- Steam is found through the registry, or `C:\Program Files (x86)\Steam`.
- Scripts run with Windows PowerShell. A file's `shell:` can pick another,
  like `[cmd, /C]`.
- Ready-made game files carry a `windows:` block with PowerShell versions of
  their scripts.
- The add-on starts `lzshade.exe` directly, with pipes and no console
  window. It tells the platforms apart by `[LZSHADE] Command` in
  `ReShade.ini`: a path starting with `/` is run through Wine, anything else
  is a Windows program.

Tested under Wine: install, update, hooks, the running-game check, and the
add-on starting `lzshade.exe` at game start (holding shader loading, and not
holding the game for a background download). Not yet tested on real Windows:
the built-in PowerShell scripts, finding Steam through the registry, and a
real game.

### macOS

There's no macOS build. Wine-based layers (CrossOver, Whisky, Apple's Game
Porting Toolkit) could run the Windows `lzshade.exe` inside the game's
bottle, with game files using `locate: install_dir`. ReShade itself only works
well where the layer goes through DXVK and MoltenVK rather than D3DMetal.
None of this has been tried.

## How the install works

- **ReShade** goes next to the game's exe under the name its graphics API
  needs ([Graphics APIs](#graphics-apis)). The version is the latest on
  reshade.me unless pinned. The DLL, `ReShade32.dll` or `ReShade64.dll`, is
  read straight out of the official installer, a .NET program with a zip
  appended, so nothing runs under Wine.
- **d3dcompiler_47.dll** goes into the prefix's `system32` for a 64-bit
  Direct3D game, with Wine's copy backed up. It comes from Mozilla's Firefox
  62.0.3 zip (the same DLL winetricks uses) and is checked against pinned
  SHA-256 hashes. Wine loads it without an override. Wine may restore its
  own copy when the launcher or Proton updates, so every update checks again.
  OpenGL doesn't use it, and a 32-bit game's is put in by hand for now.
- **Shaders and presets** come from the game's packs and repos. A pack's
  `folders` replace the game's, files its release retires are left out, and
  its `if_missing` files (like a `ReShade.ini` to start from) never overwrite
  the game's own.

lzshade keeps its downloads (the current version of each, plus any version a
game has pinned), Wine's original d3dcompiler for each game, and its state in
its data folder.

## Security notes

- **Game and pack files run code.** `locate`, `check` and hooks are shell (or
  PowerShell) scripts run as you. Only use files you trust, like any script.
- **Downloads are HTTPS only**, redirects included. d3dcompiler_47 is
  checked against pinned SHA-256 hashes, and a ReShade download must carry
  the expected version. Pack and repo zips have no published checksums, so
  HTTPS is what protects them.
- **Zips can't write outside their target.** Entries with absolute paths or
  `..` are refused, and symlinks in zips are skipped.
- **The add-on runs what `[LZSHADE] Command` names.** Anyone who can edit the
  game's `ReShade.ini` could already replace ReShade's DLL, so this adds no new
  risk, but keep the game folder writable only by you.

## Build

Needs a Rust toolchain (1.89 or newer). On Arch:
`sudo pacman -S rustup && rustup default stable`.

```bash
cargo build --release
./target/release/lzshade status
```

The game-start add-on is Windows C++ code, built with the mingw-w64 cross
compilers and embedded in the binary, once for 64-bit games and once for
32-bit ones. Without a compiler, lzshade still builds, just without that
add-on. After installing the 32-bit compiler, `cargo clean -p lzshade-core`
has the next build include its add-on.

```bash
sudo pacman -S mingw-w64-gcc                               # Arch (both)
sudo apt install g++-mingw-w64-x86-64 g++-mingw-w64-i686   # Debian, Ubuntu
```

| Add-on | Compiler | Another compiler |
|---|---|---|
| `lzshade.addon64` | `x86_64-w64-mingw32-g++` | `LZSHADE_ADDON_CXX` |
| `lzshade.addon32` | `i686-w64-mingw32-g++` | `LZSHADE_ADDON32_CXX` |

Cross-compiling the Windows build from Linux:

```bash
rustup target add x86_64-pc-windows-gnu
cargo build --release --target x86_64-pc-windows-gnu
# target/x86_64-pc-windows-gnu/release/lzshade.exe
```

On Windows, `cargo build --release` works with Rust's own toolchain. The
add-on needs MSYS2's mingw-w64 `g++`; set `LZSHADE_ADDON_CXX` if it isn't
called `x86_64-w64-mingw32-g++`. The 32-bit add-on needs MSYS2's 32-bit
(mingw32) `g++`, named by `LZSHADE_ADDON32_CXX`.

Release builds use fat LTO, one codegen unit, stripped symbols and
`panic = "abort"` (see the workspace `Cargo.toml`). The add-on is linked with
`--gc-sections` to drop unused code, with ASLR and DEP on.

## Testing

```bash
cargo test                          # all tests, local only
cargo build && addon/tests/run.sh   # the add-on under Wine
```

Tests never touch the network. The built-in packs' check scripts run
against a saved copy of the file they fetch
(`crates/core/testdata/gposingway-definitions.json`), with `curl` (or
PowerShell's `Invoke-WebRequest`) replaced by a stand-in.

`addon/tests/run.sh` builds a stand-in ReShade and game, installs lzshade
into a throwaway game folder and prefix, and checks that an update goes in
before ReShade loads shaders and that a failed update lets the game go. It
needs Wine, mingw-w64 and Python 3 (`WINE=` picks the wine binary), but no
network:
ReShade comes from a stand-in in lzshade's cache.

CI runs each check as its own job, so the run's graph shows which one failed:

| Job | Runs on | Needs |
|---|---|---|
| Format | Linux | |
| Clippy | Linux, Windows | |
| Test | Linux, Windows | |
| Release build | Linux, cross-building for Linux (static, musl) and Windows | Format, Clippy, Test |

The release build's packages are kept as the run's artifacts for a week.
Shared set-up (Rust, mingw-w64, musl, caching) lives in
`.github/actions/setup-rust`.

To release, bump `version` in `Cargo.toml`, run `cargo build` so
`Cargo.lock` follows (CI builds with `--locked`), and push both to master.
The Release workflow sees that the version has no `v` tag yet, runs all of
CI, then tags the commit (`v0.2.0`) and publishes the packages with
checksums as a GitHub release. A version like `0.2.0-rc.1` is published as a
pre-release. Don't push version tags by hand: a version that already has
its tag is taken as released.

## Layout

| Path | Contents |
|---|---|
| `games/` | Game files lzshade ships, embedded in the binary |
| `packs/` | Shader packs lzshade ships, embedded in the binary |
| `crates/core` | The library: game files, hooks, finding games, graphics APIs, ReShade, d3dcompiler, packs, repos, state. `platform/` holds what differs between Linux and Windows. |
| `crates/cli` | The `lzshade` command: `commands/` (one module per subcommand), `launch.rs` (game-start update), `background.rs`, `output.rs` |
| `addon/` | The game-start ReShade add-on (C++) with ReShade's API headers and Dear ImGui's header. `addon/tests/` tests it under Wine. |
| `.github/` | CI, the release build and releases (`workflows/`), and their shared set-up (`actions/`) |

## Roadmap

Done, as of 0.1.0:

- The CLI: install, update, uninstall and backups, per game
- Updates at game start, through a C++ ReShade add-on that holds ReShade's
  first shader load until they're in
- Shader packs and GitHub shader repositories, compute shaders included
- Linux (Wine and Proton) and Windows; Direct3D 9 to 12 and OpenGL, 32 and
  64-bit
- Releases with prebuilt Linux and Windows binaries

Next:

1. A local API in the add-on for presets, techniques and uniforms
2. Game-specific integrations, like a Dalamud plugin for FFXIV: preset switching, toggles, and rules for photo mode, cutscenes and zones
3. A full in-game effect editor, with ReShade's own overlay kept as a fallback
4. A Tauri desktop app built on `lzshade-core`

## License

Licensed under either the [MIT license](LICENSE-MIT) or the
[Apache License, Version 2.0](LICENSE-APACHE), at your option. ReShade's
headers (BSD 3-Clause) and Dear ImGui's (MIT) keep their own licenses in
`addon/third_party`.

## Credits

- [kevinlekiller/reshade-steam-proton](https://github.com/kevinlekiller/reshade-steam-proton):
  the original Linux ReShade installer this ports from
- [gposingway](https://github.com/gposingway/gposingway): the shader and
  preset pack, and its update format
- [Shadingway](https://github.com/gposingway/shadingway): ReShade add-on for FFXIV
- [ReShade](https://github.com/crosire/reshade): its add-on API headers, in
  `addon/third_party/reshade` (BSD 3-Clause)
- [Dear ImGui](https://github.com/ocornut/imgui): `imgui.h` for the add-on's
  settings and in-game messages, in `addon/third_party/imgui` (MIT)
