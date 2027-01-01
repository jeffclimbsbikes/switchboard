#!/bin/sh
# packaging/smoke.sh <switchboard>: the built program starts, is asked how it is and stops. In a home of its own
# with a stand-in for an agent, so it touches nothing of whoever runs it. POSIX, to run in any image.
set -eu
program=$1
# Short: a socket's path has a limit.
home=$(mktemp -d /tmp/sb-smoke.XXXXXX)
engine=""
trap '[ -z "$engine" ] || kill "$engine" 2>/dev/null || true; rm -rf "$home"' EXIT
mkdir "$home/bin" "$home/site"
printf '#!/bin/sh\necho 0.0.0\n' > "$home/bin/claude"
chmod +x "$home/bin/claude"
export HOME="$home" PATH="$home/bin:$PATH" SHELL=/bin/sh
unset SWITCHBOARD_CONFIG SWITCHBOARD_SERVICE XDG_CONFIG_HOME XDG_STATE_HOME

echo "version: $("$program" --version)"
"$program" paths
"$program" init --workspace "$home/site"
config=$home/.config/switchboard/config.toml
# The default port may be taken.
sed 's/127\.0\.0\.1:8787/127.0.0.1:0/' "$config" > "$config.new"
cat "$config.new" > "$config"
"$program" check

"$program" serve &
engine=$!
tries=0
until "$program" status; do
  tries=$((tries + 1))
  if [ "$tries" -ge 50 ] || ! kill -0 "$engine" 2>/dev/null; then
    echo "smoke.sh: serve did not come up" >&2
    exit 1
  fi
  sleep 0.2
done
kill -TERM "$engine"
wait "$engine"
engine=""
code=0
"$program" status || code=$?
[ "$code" = 3 ] || { echo "smoke.sh: status after the stop exited $code, not 3" >&2; exit 1; }
echo "smoke.sh: ok"
