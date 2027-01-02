set -eu
. /test/lib.sh

for who in alex sam; do
  useradd --create-home --shell /bin/sh $who
  echo "only for $who" >/home/$who/private
  chmod 600 /home/$who/private
  echo "for people on this computer" >/home/$who/open
  chmod 755 /home/$who
done
echo 'alex ALL=(ALL) NOPASSWD: ALL
sam ALL=(ALL) NOPASSWD: ALL' >/etc/sudoers.d/administrators
chmod 440 /etc/sudoers.d/administrators
# The program belongs to one of the people, as when it was installed in a home directory.
install -o alex -m 755 /target/debug/examples/door-rig $rig

echo "--- setup"
answers="--public-url https://switchboard.example.com --team example --aud abc --person alex@example.com=alex --person sam@example.com=sam"
refused "without a terminal it wants --yes" admin door setup $answers
refused "only root can" as sam $rig door setup --yes $answers
has "root by itself does not run alex's program" "$($rig door setup --yes $answers 2>&1 || true)" "/home/alex belongs to alex"
has "nor does another administrator" "$(as sam sudo $rig door setup --yes $answers 2>&1 || true)" "Nothing was done"
refused "not even to look" as sam sudo $rig door setup --dry-run $answers
test ! -e /etc/switchboard || fail "something was changed"
chmod 777 /home/alex
refused "nor alex, when everyone can replace it" admin door setup --dry-run $answers
chgrp users /home/alex
chmod 775 /home/alex
refused "nor when a shared group can" admin door setup --dry-run $answers
chgrp alex /home/alex
admin door setup --dry-run $answers >/dev/null
ok "a group of alex's own is fine"
chmod 755 /home/alex
admin door setup --dry-run $answers
refused "a dry run made no account" id switchboard-door
test ! -e /etc/switchboard || fail "a dry run wrote something"
refused "an unknown account" admin door setup --yes $answers --person kim@example.com=kim
refused "root's account" admin door setup --yes $answers --person kim@example.com=root
admin door setup --yes $answers
systemd-analyze verify switchboard-door.service
systemctl is-active --quiet switchboard-door || fail "the service does not run"
until_true test -S $door
same "alex's directory" "$(stat -c '%U %a' /run/switchboard/alex)" "alex 711"
same "the directory above" "$(stat -c '%U %a' /run/switchboard)" "root 755"
same "the config" "$(stat -c '%U %G %a' /etc/switchboard/door.toml)" "root switchboard-door 640"
same "the program" "$(stat -c '%U %a' /usr/local/libexec/switchboard-door)" "root 755"
same "the tokens" "$(stat -c '%U %a' /var/lib/switchboard-door)" "switchboard-door 700"

snapshot() {
  find /etc/switchboard /etc/systemd/system /etc/tmpfiles.d /usr/local/libexec /run/switchboard -printf '%p %i %T@ %U %m\n' | sort
  systemctl show -p MainPID switchboard-door
  cat /etc/passwd /etc/group
}
before=$(snapshot)
has "the second time" "$(admin door setup --yes $answers)" "Nothing to change."
has "and with nothing said" "$(admin door setup --yes)" "Nothing to change."
same "really nothing changed" "$(snapshot)" "$before"
same "the list" "$(admin door people | tr '\t\n' '  ')" "alex@example.com alex sam@example.com sam "

echo "--- whose program root runs"
has "sam is sent to the front door's own copy" "$(as sam sudo $rig door people 2>&1 || true)" "sudo $own door people"
has "which works for every administrator" "$(as sam sudo $own door people)" "alex@example.com"
has "but cannot upgrade itself" "$(as sam sudo $own door setup --yes)" "cannot upgrade itself"
same "and changed nothing" "$(snapshot)" "$before"
{ cat $rig; echo newer; } >/home/sam/downloaded
chown sam /home/sam/downloaded
chmod 755 /home/sam/downloaded
as sam sudo /home/sam/downloaded door setup --yes >/dev/null
cmp /home/sam/downloaded $own || fail "sam's own download did not become the front door's program"
ok "sam upgrades with their own download"
until_true test -S $door
admin door setup --yes >/dev/null
until_true test -S $door

echo "--- each to their own"
has "no engine yet" "$(ask token-alex-0 /mcp -X POST)" '"jsonrpc":"2.0"'
same "which is a 503" "$(status token-alex-0 /mcp -X POST)" 503
engine alex
engine sam
has "alex" "$(ask token-alex-0 /mcp -X POST)" "engine=alex email=alex@example.com"
has "sam" "$(ask token-sam-0 /dashboard/api/state)" "engine=sam email=sam@example.com"
same "a wrong token" "$(ask token-alex-9 /mcp)" "sign in first
401"
same "someone not listed looks the same" "$(ask token-kim-0 /mcp)" "sign in first
401"
forged=$(ask token-sam-0 /mcp -H 'x-switchboard-email: alex@example.com' -H 'connection: x-switchboard-email' -H 'cookie: a=b')
has "a forged sender is ignored" "$forged" "engine=sam email=sam@example.com"
case "$forged" in *cookie* | *authorization*) fail "secrets reached the engine: $forged" ;; esac

echo "--- the engine's socket"
direct() { as "$1" curl -s -m 10 --unix-socket /run/switchboard/alex/engine.sock -H 'x-switchboard-email: alex@example.com' http://x/mcp; }
asked=$(journalctl -u engine-alex -o cat | grep -c '^asked')
for other in sam root; do
  code=0
  direct $other >/dev/null || code=$?
  # Hung up on without a word. Which of these curl says depends on how soon; that the engine is there, alex shows below.
  case $code in 7 | 52 | 55 | 56) ok "$other is hung up on by alex's engine" ;; *) fail "$other on alex's socket: curl said $code" ;; esac
done
same "alex's engine heard nothing" "$(journalctl -u engine-alex -o cat | grep -c '^asked')" "$asked"
has "alex can" "$(direct alex)" "engine=alex"

echo "--- posing as an engine"
refused "sam cannot remove alex's socket" as sam rm -f /run/switchboard/alex/engine.sock
refused "sam cannot put one there" as sam touch /run/switchboard/alex/other.sock
refused "sam cannot make a directory for someone" as sam mkdir /run/switchboard/kim
refused "sam cannot take the front door's address" as sam touch /run/switchboard/switchboard-door/x
# Even if one got there, first with its real owner, then with one that looks right.
systemctl stop engine-alex
systemd-run -q --collect --uid sam --unit pretend $rig pretend /run/switchboard/sam/pretend.sock
until_true test -S /run/switchboard/sam/pretend.sock
mv /run/switchboard/sam/pretend.sock /run/switchboard/alex/engine.sock
chmod 666 /run/switchboard/alex/engine.sock
same "sam's socket in alex's place" "$(status token-alex-0 /mcp)" 503
same "was not even connected to" "$(journalctl -u pretend -o cat | grep -c '^got' || true)" 0
chown alex /run/switchboard/alex/engine.sock
same "sam's process behind alex's socket" "$(status token-alex-0 /mcp)" 503
heard() { journalctl -u pretend -o cat | grep '^got'; }
until_true heard
same "got nothing" "$(heard)" "got 0 bytes"
systemctl stop pretend
engine alex
has "alex's engine replaced what was left" "$(ask token-alex-0 /mcp)" "engine=alex"

echo "--- what the front door can read"
refused "its account cannot read alex's file" as switchboard-door cat /home/alex/private
pid=$(systemctl show -p MainPID --value switchboard-door)
same "it runs as its own account" "$(stat -c %U /proc/$pid)" switchboard-door
has "what everyone can read, its account can too" "$(as switchboard-door cat /home/alex/open)" "for people"
refused "but the service sees no home directory at all" nsenter -t "$pid" -m setpriv --reuid switchboard-door --regid switchboard-door --clear-groups cat /home/alex/open
refused "sam cannot read the list" as sam cat /etc/switchboard/door.toml
refused "sam cannot read the tokens" as sam ls /var/lib/switchboard-door

echo "--- removing someone"
stream() { curl -sN -m 60 --unix-socket $door -H "authorization: Bearer token-$1-0" http://x/dashboard/stream >/tmp/$1.stream; }
{ code=0; stream sam || code=$?; echo $code >/tmp/sam.end; } &
{ code=0; stream alex || code=$?; echo $code >/tmp/alex.end; } &
until_true test -s /tmp/sam.stream
until_true test -s /tmp/alex.stream
sudo $own door people remove SAM@example.com
until_true test -s /tmp/sam.end
[ "$(cat /tmp/sam.end)" != 0 ] || fail "sam's stream ended as if it was complete"
[ "$(cat /tmp/sam.end)" != 28 ] || fail "sam's stream went on"
ok "sam's stream was cut off"
size=$(stat -c %s /tmp/alex.stream)
more() { [ "$(stat -c %s /tmp/alex.stream)" -gt "$size" ]; }
until_true more
test ! -e /tmp/alex.end || fail "alex's stream ended too"
ok "alex's goes on"
same "sam is refused" "$(status token-sam-0 /mcp)" 401
same "the front door kept running" "$(systemctl show -p MainPID --value switchboard-door)" "$pid"
sudo $own door people add sam@example.com sam >/dev/null
again() { [ "$(status token-sam-1 /mcp)" = 200 ]; }
until_true again
same "an old token stays dead" "$(status token-sam-0 /mcp)" 401

echo "--- a list others can write"
chmod o+w /etc/switchboard/door.toml
refused "the front door does not start with it" systemctl restart switchboard-door
refused "setup does not trust it" admin door setup --yes
chmod o-w /etc/switchboard/door.toml
admin door setup --yes >/dev/null
has "and starts again" "$(ask token-alex-0 /mcp)" "engine=alex"
