# shellcheck shell=bash
# Sourced by the release workflow: makes git reach the Homebrew tap with the deploy key in TAP_KEY.
(umask 077 && printf '%s\n' "$TAP_KEY" > "$RUNNER_TEMP/tap-key")
# GitHub's published host key, so nothing is trusted on first use.
echo 'github.com ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl' > "$RUNNER_TEMP/tap-hosts"
export GIT_SSH_COMMAND="ssh -i $RUNNER_TEMP/tap-key -o IdentitiesOnly=yes -o UserKnownHostsFile=$RUNNER_TEMP/tap-hosts -o StrictHostKeyChecking=yes"
