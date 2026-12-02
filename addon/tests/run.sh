#!/bin/sh
# Tests lzshade's ReShade add-on under Wine, with a stand-in ReShade
# (src/fake_reshade.cpp) and a stand-in game (src/host.cpp) that loads both
# and sets up ReShade's effect runtime the way a game would.
#
# It installs lzshade into a throwaway game folder and Wine prefix, with a
# small local test pack, and checks that at game start:
#   1. with nothing to update, the game is let go and the on_launch hook runs
#   2. a pack update goes in before ReShade is let load shaders
#   3. a failed update lets the game go and says why
#   4. an update still holds shaders when a throwaway device comes first
#
# Needs Wine, the mingw-w64 compiler and Python 3, and no network: ReShade
# comes from a stand-in put in lzshade's cache, the pack's zips are made
# locally, and lzshade's web requests go to a closed local port. Usage, from
# the repository:
#
#   cargo build && addon/tests/run.sh [path/to/lzshade]
#
# WINE picks the wine binary (default: wine), and LZSHADE_ADDON_CXX the
# compiler (default: x86_64-w64-mingw32-g++).
set -eu

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
lzshade=$(realpath "${1:-$root/target/debug/lzshade}")
wine=${WINE:-wine}
case $wine in
*/*) wineserver=$(dirname "$wine")/wineserver ;;
*) wineserver=wineserver ;;
esac
cxx=${LZSHADE_ADDON_CXX:-x86_64-w64-mingw32-g++}

work=$(mktemp -d "${TMPDIR:-/tmp}/lzshade-addon-test.XXXXXX")
game=$work/game
export WINEPREFIX=$work/pfx WINEDEBUG=-all
export LZSHADE_CONFIG_DIR=$work/config LZSHADE_DATA_DIR=$work/data
cleanup() {
	"$wineserver" -k 2>/dev/null || true
	rm -rf "$work"
}
trap cleanup EXIT
# dash skips the EXIT trap when interrupted; exiting runs it.
trap 'exit 130' INT
trap 'exit 143' TERM
[ -n "${LZSHADE_TEST_KEEP:-}" ] && trap - EXIT

step() { printf '\n==> %s\n' "$*"; }
fail() {
	printf 'FAILED: %s\n' "$*" >&2
	[ -f "$work/host.log" ] && sed 's/^/    /' "$work/host.log" >&2
	exit 1
}
# Fails unless `first` appears in host.log before `then`.
in_order() {
	awk -v a="$1" -v b="$2" 'index($0, a) && !seen_a { seen_a = NR } index($0, b) && !seen_b { seen_b = NR }
		END { exit !(seen_a && seen_b && seen_a < seen_b) }' "$work/host.log" ||
		fail "expected \"$1\" before \"$2\""
}
has() { grep -qF "$1" "$work/host.log" || fail "expected \"$1\""; }

step "Building the stand-in ReShade and game"
mkdir -p "$game/bin"
flags="-std=c++20 -O2 -Wno-attributes -static -static-libgcc -static-libstdc++ -DNOMINMAX -DWIN32_LEAN_AND_MEAN -DUNICODE -D_UNICODE"
includes="-I $root/addon/compat -I $root/addon/third_party/reshade -I $root/addon/third_party/imgui -I $here/src"
# shellcheck disable=SC2086
"$cxx" $flags $includes -shared "$here/src/fake_reshade.cpp" -o "$game/bin/fake_reshade.dll"
# shellcheck disable=SC2086
"$cxx" $flags $includes "$here/src/host.cpp" -lgdi32 -luser32 -o "$game/bin/host.exe"
touch "$game/bin/TestGame.exe"

step "Making a Wine prefix"
WINEDLLOVERRIDES="mscoree,mshtml=" "$wine" wineboot -i >/dev/null 2>&1 || true
"$wineserver" -w
[ -d "$WINEPREFIX/drive_c" ] || fail "wineboot didn't create the prefix at $WINEPREFIX"

step "Setting up a test game and pack"
mkdir -p "$work/config/games" "$work/config/packs" "$work/data/cache"
# TestGame.exe is an empty stand-in, so the file says what it renders with
# rather than lzshade reading it from the exe.
cat >"$work/config/games/testgame.yaml" <<EOF
name: Test Game
exe: bin/TestGame.exe
api: dxgi
bits: 64
locate:
  install_dir: $game
  prefix: $WINEPREFIX
d3dcompiler: false
hooks:
  on_launch: echo "on_launch ran, updated [\$LZSHADE_UPDATED]"
EOF
cat >"$work/config/packs/testpack.yaml" <<EOF
games: {id: [testgame]}
check: |
  echo "version=\$(cat '$work/pack-version')"
  echo url=https://example.invalid/testpack.zip
  echo remove=testshaders/retired.fx
folders: [testshaders]
search_paths: {effects: ['.\\testshaders\\**']}
EOF
make_pack() {
	printf '%s\n' "$1" >"$work/pack-version"
	python3 -I - "$work/data/cache/testpack-$1.zip" "$1" <<'EOF'
import sys, zipfile
with zipfile.ZipFile(sys.argv[1], "w") as z:
    z.writestr("testshaders/Effect.fx", "// version " + sys.argv[2])
    z.writestr("testshaders/retired.fx", "// retired")
EOF
}
make_pack 1.0
# The ReShade DLL lzshade would download: only its version resource matters,
# since the stand-in game loads the stand-in ReShade, not dxgi.dll.
python3 -I - "$work/data/cache/ReShade64-6.8.0-Addon.dll" <<'EOF'
import sys
def utf16z(text):
    return (text + "\0").encode("utf-16-le")
with open(sys.argv[1], "wb") as dll:
    dll.write(b"MZ" + bytes(62) + utf16z("ProductName") + utf16z("ReShade")
              + utf16z("ProductVersion") + utf16z("6.8.0"))
EOF
# Keeps the test off the network: lzshade's HTTP client honours these, so a
# request (like the check for a newer ReShade) fails at once.
export https_proxy=http://127.0.0.1:9 HTTPS_PROXY=http://127.0.0.1:9
export http_proxy=http://127.0.0.1:9 ALL_PROXY=http://127.0.0.1:9
unset NO_PROXY no_proxy
"$lzshade" --game testgame install --reshade-version 6.8.0 </dev/null

run_game() {
	(cd "$game/bin" && "$wine" ./host.exe 2 1000 0 "${1:-0}") >"$work/host.log" 2>&1 || fail "the stand-in game failed"
}

step "1. Nothing to update"
run_game
has "Everything is up to date."
in_order "on_launch ran, updated []" "init_effect_runtime returned"
has "second runtime set-up took 0 ms"

step "2. A pack update before shaders load"
make_pack 1.1
run_game
in_order "Updated testpack 1.1." "init_effect_runtime returned"
grep -q '"testpack": "1.1"' "$work/data/state.json" || fail "the state doesn't record testpack 1.1"
# ReShade, and so the pack, go next to the exe, in bin/.
grep -q "version 1.1" "$game/bin/testshaders/Effect.fx" || fail "Effect.fx isn't 1.1's"
[ ! -e "$game/bin/testshaders/retired.fx" ] || fail "retired.fx went in"

step "3. A failed update"
cp "$work/data/state.json" "$work/state.json"
printf '{ broken' >"$work/data/state.json"
run_game
in_order "Update failed" "init_effect_runtime returned"
has "[lzshade##result] lzshade: update failed"
cp "$work/state.json" "$work/data/state.json"

step "4. A throwaway device before the real one"
make_pack 1.2
run_game 1
in_order "released the throwaway device" "init_effect_runtime returned"
in_order "Updated testpack 1.2." "init_effect_runtime returned"
[ "$(grep -c "on_launch ran" "$work/host.log")" = 1 ] || fail "the update didn't run exactly once"

printf '\nAll add-on tests passed.\n'
