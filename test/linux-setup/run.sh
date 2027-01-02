#!/bin/sh
# `switchboard setup` for an ordinary user on a Linux computer with systemd, in a container. Needs only Docker.
set -eu
cd "$(dirname "$0")"
project="${PROJECT:-sb-setup-$(od -An -N4 -tx1 /dev/urandom | tr -d ' \n')}"
compose() { docker compose -p "$project" "$@"; }
trap 'compose down -v --rmi local --remove-orphans >/dev/null 2>&1' EXIT
trap 'exit 1' INT TERM

docker volume create switchboard-cargo-registry >/dev/null
compose run --rm build
compose up -d --build computer
compose exec -T computer sh /test/check.sh
echo "The computer starts again."
compose restart computer
compose exec -T computer sh /test/after-restart.sh
echo "All fine."
