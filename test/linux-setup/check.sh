# shellcheck source=test/linux-setup/lib.sh
. /test/lib.sh

# Installed as the tarball is.
alex mkdir -p $home/.local/bin $home/.local/share/systemd/user
alex cp /target/debug/switchboard $sb
alex cp /package/switchboard.service $home/.local/share/systemd/user/
# Alex logs in.
systemctl start user@1000.service
until_true alex systemctl --user show-environment

try alex $sb setup --folder $home/code --agent claude --no-owner --service --no-control --yes
[ $code = 0 ] || fail "setup exited $code: $said"
has "setup starts the service" "$said" "done: Start switchboard now"
has "status answers at once" "$(alex $sb status 2>&1)" "running"
has "it stays up after logout" "$(loginctl show-user alex --property=Linger)" "Linger=yes"
try alex $sb setup --yes
has "a second run changes nothing" "$said" "Nothing to change."

# A client that connects while the service restarts waits for it.
before=$(engine_pid)
alex curl -s -X POST --unix-socket $state/control.sock http://x/v1/restart >/dev/null
until_true sh -c "! kill -0 $before"
initialize='{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}'
{ echo "$initialize"; sleep 20; } | alex $sb stdio > /tmp/stdio.out 2>&1 &
client=$!
until_true grep -q serverInfo /tmp/stdio.out
ok "stdio answers through the restart"
until_true running
[ "$(engine_pid)" != "$before" ] || fail "the engine did not restart"
ok "the service holds the state directory, not the client"
kill $client 2>/dev/null || true
wait $client 2>/dev/null || true

# A unit `brew services` made earlier is taken over.
alex systemctl --user disable --now switchboard
alex mkdir -p $home/.config/systemd/user
alex cp /package/switchboard.service $home/.config/systemd/user/sh.brew.switchboard.service
alex systemctl --user daemon-reload
alex systemctl --user enable --now sh.brew.switchboard.service
until_true running
try alex $sb setup --service --yes
[ $code = 0 ] || fail "setup over Homebrew's unit exited $code: $said"
has "setup takes over Homebrew's unit" "$said" "brew services"
until_true running
[ "$(alex systemctl --user is-enabled sh.brew.switchboard.service)" = disabled ] || fail "Homebrew's unit is still on"
[ "$(alex systemctl --user is-active switchboard)" = active ] || fail "our unit is not active"
ok "one unit, ours"

try no_session $sb setup --service --yes
[ $code = 1 ] || fail "without a user session setup exited $code: $said"
has "no user session is a failure" "$said" "Not running in the background"

loginctl disable-linger alex
systemctl start user@1000.service
until_true alex systemctl --user show-environment
systemctl mask --now polkit.service >/dev/null 2>&1
try alex $sb setup --service --yes
[ $code = 1 ] || fail "with linger refused setup exited $code: $said"
has "linger refused is a failed step" "$said" "sudo loginctl enable-linger alex"
systemctl unmask polkit.service >/dev/null 2>&1
try alex $sb setup --service --yes
[ $code = 0 ] || fail "setup exited $code: $said"
has "and works once allowed" "$(loginctl show-user alex --property=Linger)" "Linger=yes"
