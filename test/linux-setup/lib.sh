home=/home/alex
sb=$home/.local/bin/switchboard
state=$home/.local/state/switchboard

fail() {
  echo "FAILED: $*" >&2
  journalctl --no-pager -n 40 _UID=1000 >&2 || true
  exit 1
}
ok() { echo "ok  $*"; }
has() { case "$2" in *"$3"*) ok "$1" ;; *) fail "$1: no '$3' in '$2'" ;; esac; }
lacks() { case "$2" in *"$3"*) fail "$1: '$3' in '$2'" ;; *) ok "$1" ;; esac; }
until_true() { n=0; until "$@" >/dev/null 2>&1; do n=$((n + 1)); [ $n -lt 200 ] || fail "waited too long for: $*"; sleep 0.1; done; }

# What alex types. In their slice, or logind would not take the process for theirs.
in_slice() {
  systemd-run -q --pipe --wait --collect --uid alex --gid alex --slice user-1000.slice \
    -E HOME=$home -E USER=alex -E SHELL=/bin/sh -E PATH=/usr/local/bin:/usr/bin:/bin "$@"
}
alex() { in_slice -E XDG_RUNTIME_DIR=/run/user/1000 "$@"; }
# With no way to systemd, as after `su`.
no_session() { in_slice "$@"; }
running() { alex $sb status >/dev/null; }
engine_pid() { alex $sb status --json | sed -n 's/.*"pid":\([0-9]*\).*/\1/p'; }

# Runs a command and keeps what it said and how it exited.
try() { code=0; said=$("$@" 2>&1) || code=$?; }

until_true systemctl list-units
systemctl is-system-running --wait >/dev/null 2>&1 || true
