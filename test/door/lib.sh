rig=/home/alex/switchboard
own=/usr/local/libexec/switchboard-door
door=/run/switchboard/switchboard-door/door.sock

fail() {
  echo "FAILED: $*" >&2
  journalctl --no-pager -n 40 -u switchboard-door >&2 || true
  exit 1
}
ok() { echo "ok  $*"; }
same() { [ "$2" = "$3" ] || fail "$1: expected '$3', got '$2'"; ok "$1"; }
has() { case "$2" in *"$3"*) ok "$1" ;; *) fail "$1: no '$3' in '$2'" ;; esac; }
refused() { what=$1; shift; if "$@" >/dev/null 2>&1; then fail "$what"; fi; ok "$what"; }
until_true() { n=0; until "$@" >/dev/null 2>&1; do n=$((n + 1)); [ $n -lt 100 ] || fail "waited too long for: $*"; sleep 0.1; done; }
as() { account=$1; shift; setpriv --reuid "$account" --regid "$(id -g "$account")" --clear-groups "$@"; }

# Alex is an administrator, and installed the program.
admin() { as alex sudo $rig "$@"; }

# ask <token> <path> [curl options]: what the front door answers, with the status on the last line
ask() { token=$1; path=$2; shift 2; curl -s -m 10 --unix-socket $door -H "authorization: Bearer $token" -w '%{http_code}' "$@" "http://x$path"; }
status() { ask "$@" -o /dev/null; }
engine() { systemd-run -q --collect --uid "$1" --unit "engine-$1" $rig engine "$1"; until_true as "$1" curl -sf --unix-socket "/run/switchboard/$1/engine.sock" http://x/; }
started() { systemctl list-units >/dev/null 2>&1; }
until_true started
systemctl is-system-running --wait >/dev/null 2>&1 || true
