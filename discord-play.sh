#!/bin/sh
# Invoked from VIctory's run.conf with the launcher PID and active Wine prefix.
set -eu
root=$(dirname "$(readlink -f "$0")")
bin="$root/target/release/multi-discord"
[ -x "$bin" ] || exit 0
status="$2/drive_c/users/steamuser/AppData/Local/victory/mods/Multi/status.ini"
exec flock -n -F "${XDG_RUNTIME_DIR:-$HOME}/kerosene-multi-discord.lock" "$bin" "$status" "$1"
