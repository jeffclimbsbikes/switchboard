# shellcheck source=test/linux-setup/lib.sh
. /test/lib.sh

# Nobody logs in.
until_true running
ok "after a reboot the service runs with nobody logged in"

# The state directory becomes somebody else's.
chown root:root $state
alex systemctl --user restart --no-block switchboard
down() { ! running; }
until_true down
try alex $sb setup --yes
[ $code = 1 ] || fail "setup over a broken state directory exited $code: $said"
has "setup says the step failed" "$said" "failed: Start switchboard"
has "and why" "$said" "belongs to another account"
lacks "and claims nothing" "$said" "done: Start switchboard"

chown alex:alex $state
try alex $sb setup --yes
[ $code = 0 ] || fail "setup after the repair exited $code: $said"
until_true running
ok "the service comes back"
