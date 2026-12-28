#!/bin/sh
# Stands in for ssh: parses `-T -o ... <host> -- <string>` and runs the string with `bash -c` as a clean
# "remote" (own HOME, no inherited environment). $FAKE_SSH_LOG gets one record per call; the host
# `down-host` is unreachable (exit 255).
while [ $# -gt 0 ]; do
  case "$1" in
    -T) shift ;;
    -o) opts="$opts $2"; shift 2 ;;
    --) shift; break ;;
    *) [ -z "$host" ] && host="$1"; shift ;;
  esac
done
cmd="$*"
if [ -n "$FAKE_SSH_LOG" ]; then
  # One write per record: concurrent calls interleave lines where sh's printf is line-buffered (macOS).
  printf 'HOST %s\nOPTS%s\nCMD %s\n--END--\n' "$host" "$opts" "$cmd" > "$FAKE_SSH_LOG.$$"
  cat "$FAKE_SSH_LOG.$$" >> "$FAKE_SSH_LOG"
  rm -f "$FAKE_SSH_LOG.$$"
fi
[ "$host" = "down-host" ] && exit 255
exec env -i HOME="$FAKE_SSH_HOME" PATH="$PATH" CLAUDE_CONFIG_DIR="$FAKE_SSH_HOME/.claude" bash -c "$cmd"
