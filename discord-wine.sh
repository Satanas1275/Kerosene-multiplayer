#!/bin/sh
set -eu
root=$(dirname "$(readlink -f "$0")")
status=${1:-"$root/../../local/prefix/drive_c/users/steamuser/AppData/Local/victory/mods/Multi/status.ini"}
bin="$root/target/release/multi-discord"
if [ ! -x "$bin" ]; then
    cargo build --manifest-path "$root/Cargo.toml" --locked --release --bin multi-discord
fi
exec "$bin" "$status"
