#!/bin/bash
# A test lobby, without needing a second game.
#
#   ./test-lobby.sh             create a lobby and print its code: type that
#                               code in the game (press 1: the Multiplayer page, then
#                               Lobby code) and a player called `bot` joins you
#   ./test-lobby.sh ABC234      the other way round: join the lobby the game
#                               made, as that same `bot`
#
# Both run `multiprobe`, the mod's network half with a fake ped, for a day by
# default (KM_SECONDS overrides).  The bot sends nothing until a real player has
# spoken, then walks a slow circle around them, always facing them -- so the ped
# appears beside you rather than flying in from an invented position.  Every
# packet it receives is printed: it is the first place to look when no ped
# appears.  Stop it with ctrl-c.
set -euo pipefail
cd "$(dirname "$(readlink -f "$0")")"

first="${1-}"
mode=create
code=""
case "$first" in
  "" | --create) ;;
  --join)
    shift || true
    code="${1-}"
    ;;
  -*) code="" ;;
  *) code="$first" ;;
esac
if [ -n "$code" ]; then
  mode=join
elif [ "$first" = "--join" ] || [ "$first" != "" ] && [ "$first" != "--create" ]; then
  echo "usage: $0 [LOBBY_CODE]" >&2
  echo "       $0            creates a lobby and prints its code" >&2
  echo "       $0 ABC234     joins the lobby with that code as a bot" >&2
  exit 2
fi
seconds="${KM_SECONDS:-86400}"

echo "building multiprobe (release)..." >&2
cargo build --quiet --release --bin multiprobe
bin=target/release/multiprobe

echo >&2
if [ "$mode" = create ]; then
  echo "A test lobby is being created.  Its code is printed below: in the game," >&2
  echo "F7 > Multiplayer > Lobby code, type it, Enter.  Restart the game instead" >&2
  echo "if you prefer: lobby_code=CODE in Multi/settings.ini, then start." >&2
else
  echo "Joining lobby $code as a bot, for a day.  The game must be in that lobby:" >&2
  echo "start it with the code in the Multiplayer page (press 1) first." >&2
fi
echo >&2

if [ "$mode" = create ]; then
  args=(--create)
else
  args=(--join "$code")
fi

"$bin" "${args[@]}" --bot --seconds "$seconds" | while IFS= read -r line; do
  printf '%s\n' "$line"
  case "$line" in
    "multi: lobby "*)
      made=${line#multi: lobby }
      made=${made%% *}
      printf '\n  === lobby code: %s (type it in the game) ===\n\n' "$made"
      ;;
  esac
done
