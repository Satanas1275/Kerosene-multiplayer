#!/bin/bash
# Installs Kerosene Multi, the co-op mod of this repository, into the Wine
# prefix's mods folder, %LOCALAPPDATA%\victory\mods, where ViceHook loads it as
# Multi.asi:
#
#   ./install.sh            build (release, x86_64-pc-windows-msvc) and install
#   ./install.sh --no-build install what is already built
#   ./install.sh --list     show what the mods folder holds
#   ./install.sh --remove   take Multi.asi and Multi\ out again
#   ./install.sh --run      install, then start the game (with the emulator)
#   ./install.sh --solo     join the public lobby hosted by this game
#   ./install.sh --bot CODE a virtual player joining lobby CODE (one game only)
#   ./install.sh --check CODE  audit what the lobby's host sends (pass/fail)
#
#   --prefix DIR  the Wine prefix, when $WINEPREFIX is not set
#
# The mod is only a ViceHook plugin: ViceHook.dll (installed with Kerosene) must
# already be in that mods folder. The Windows build is linked with lld-link
# against an MSVC SDK, taken from $KM_MSVC_SYSROOT or from the emulator
# checkout beside this one; no other part of it is used.
set -euo pipefail
self=$(readlink -f "$0")
root=$(dirname "$self")

usage() {
  echo "usage: install.sh [--prefix DIR] [--no-build|--run|--list|--remove|--solo|--bot CODE|--check CODE]"
}

prefix=${WINEPREFIX:-}
action=
code=
while [ $# -gt 0 ]; do
  case $1 in
    --prefix) prefix=${2:-}; shift 2 || { usage; exit 1; } ;;
    --bot|--check) code=${2:-}; action=$1; shift 2 || { usage; exit 1; } ;;
    --no-build|--run|--list|--remove|--solo) action=$1; shift ;;
    -h|--help) usage; exit 0 ;;
    *) usage; exit 1 ;;
  esac
done
if [ -z "$prefix" ]; then
  echo "which Wine prefix? set WINEPREFIX, or pass --prefix DIR"
  exit 1
fi
prefix=$(readlink -f "$prefix")

# The prefix's mods folder: %LOCALAPPDATA%\victory\mods of the user that has
# ViceHook.dll (Wine also has a Default profile), else of the first real one.
mods=
fallback=
for user in "$prefix"/drive_c/users/*; do
  [ -d "$user/AppData/Local" ] || continue
  fallback=${fallback:-$user/AppData/Local/victory/mods}
  if [ -f "$user/AppData/Local/victory/mods/ViceHook.dll" ]; then
    mods=$user/AppData/Local/victory/mods
    break
  fi
done
mods=${mods:-$fallback}
if [ -z "$mods" ]; then
  echo "no Wine user in $prefix: start the game once to create the prefix, then again"
  exit 1
fi

case $action in
  --solo)
    options=()
    if [ -n "${KM_BOT_CONTROL:-}" ]; then options=(--control "$KM_BOT_CONTROL"); fi
    exec cargo run -q --locked --manifest-path "$root/Cargo.toml" --bin multiprobe -- \
      --solo --status "$mods/Multi/status.ini" --seconds 86400 "${options[@]}"
    ;;
  --bot)
    # The virtual player: it joins the lobby the game made and walks a ped
    # around your character, so one game is enough to see a remote player.
    if [ -z "$code" ]; then
      echo "which lobby? the 6-character code the game shows at the top of the screen"
      usage
      exit 1
    fi
    echo "virtual player joining $code: a ped walks around you (ctrl-c stops it)"
    exec cargo run -q --manifest-path "$root/Cargo.toml" \
      --bin multiprobe -- --join "$code" --bot --seconds 86400
    ;;
  --check)
    # The audit: joins the lobby as a player and says what the host's packets
    # hold and what they do not.  No game involved on this side.
    if [ -z "$code" ]; then
      echo "which lobby? the 6-character code the game shows at the top of the screen"
      usage
      exit 1
    fi
    exec cargo run -q --manifest-path "$root/Cargo.toml" \
      --bin synccheck -- --join "$code"
    ;;
  --list)
    echo "mods folder: $mods"
    [ -f "$mods/Multi.asi" ] && echo "  Multi.asi   co-op mod" || echo "  Multi.asi   (not installed)"
    [ -f "$mods/Multi/settings.ini" ] && echo "  Multi/      settings.ini"
    exit 0
    ;;
  --remove)
    rm -f "$mods/Multi.asi"
    rm -rf "$mods/Multi"
    echo "removed Multi.asi and Multi/ from $mods"
    exit 0
    ;;
esac

built=$root/target/x86_64-pc-windows-msvc/release/kerosene_multi.dll

if [ "$action" != "--no-build" ]; then
  sdk=${KM_MSVC_SYSROOT:-}
  if [ -z "$sdk" ]; then
    # This checkout lives in the emulator's apps/ when it is the one beside it,
    # and standalone otherwise: look in both places.
    for candidate in "$root/../../deps/msvc" "$root/../VIctory-xmem-kerosene/deps/msvc" "$root/deps/msvc"; do
      if [ -d "$candidate" ]; then
        sdk=$(readlink -f "$candidate")
        break
      fi
    done
  fi
  if [ -z "$sdk" ]; then
    echo "no MSVC SDK to link against: set KM_MSVC_SYSROOT to one with a winsysroot layout"
    exit 1
  fi
  if command -v rustup >/dev/null \
     && ! rustup target list --installed 2>/dev/null | grep -qx x86_64-pc-windows-msvc; then
    echo "adding the x86_64-pc-windows-msvc target to this toolchain..."
    rustup target add x86_64-pc-windows-msvc
  fi
  echo "building kerosene_multi.dll (x86_64-pc-windows-msvc, release)..."
  # cargo and lld-link split these on whitespace, so a space in the path breaks /winsysroot.
  export KM_MSVC_SYSROOT="$sdk"
  export CARGO_BUILD_TARGET=x86_64-pc-windows-msvc
  export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-$root/target}
  export CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER=lld-link
  export CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS="-C target-cpu=x86-64-v3 -Clink-arg=/winsysroot:$sdk"
  cargo build --release --locked --manifest-path "$root/Cargo.toml"
fi
if [ ! -f "$built" ]; then
  echo "not built: $built is missing (run ./install.sh without --no-build)"
  exit 1
fi
if [ ! -f "$mods/ViceHook.dll" ]; then
  echo "ViceHook.dll is missing from $mods: install Kerosene first"
  exit 1
fi

mkdir -p "$mods/Multi"
cp -f "$built" "$mods/Multi.asi"
if [ ! -f "$mods/Multi/settings.ini" ]; then
  cp "$root/settings.example.ini" "$mods/Multi/settings.ini"
  echo "settings: $mods/Multi/settings.ini (new; edit it before playing)"
else
  # The shipped default moved from an ambient ped to the protagonist: a file
  # that still has the old default comes along, edited settings are left alone.
  if grep -qx 'ped_model=a_m_y_skater_01' "$mods/Multi/settings.ini"; then
    sed -i 's/^ped_model=a_m_y_skater_01$/ped_model=player_story000_00/' "$mods/Multi/settings.ini"
    echo "settings: $mods/Multi/settings.ini (ped_model now the protagonist)"
  else
    echo "settings: $mods/Multi/settings.ini (kept)"
  fi
fi
echo "installed: $mods/Multi.asi"

if [ "$action" = "--run" ]; then
  launcher=${KM_RUNNER:-$root/../../run.sh}
  [ -x "$launcher" ] || launcher=$root/../VIctory-xmem-kerosene/run.sh
  if [ ! -x "$launcher" ]; then
    echo "no launcher: set KM_RUNNER to the emulator's run.sh, or start the game yourself"
    exit 1
  fi
  exec "$launcher" play
fi
cat <<EOF

Start the game (the emulator's ./run.sh play).
  - In game, press 1: the mod's own MULTI page (Kerosene's Multiplayer page is
    still there).  The mod starts off (enabled=0); that switch turns it on.
  - Create a private lobby from the page: the code is shown at the top of the
    screen and in ViceHook.log.  Or create a public one, which has no code.
  - The others join from the same page: "join with a code", or "public
    lobbies" for the listed ones.
  - Change your name on that page: it reconnects you to the same lobby under
    the new name, or leaves you offline if that lobby is gone.
  - The status line sits at the top centre; hold players_key (alt by default)
    to list who is in the lobby.  F8 hides it; ViceHook.log tells the rest.
  - Alone for now? ./install.sh --bot <code> joins as a virtual player and
    walks a ped around your character, so one game is enough to try it.
  - ./install.sh --check <code> joins the same way and audits what your host
    sends: packet rate, clock and weather, peds and cars.  It prints a report
    and exits 1 if something does not hold.
EOF
