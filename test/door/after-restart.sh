set -eu
. /test/lib.sh

until_true systemctl is-active --quiet switchboard-door
same "alex's directory is back" "$(stat -c '%U %a' /run/switchboard/alex)" "alex 711"
has "nothing to set up again" "$(admin door setup --yes)" "Nothing to change."
engine alex
has "alex" "$(ask token-alex-0 /mcp)" "engine=alex email=alex@example.com"
