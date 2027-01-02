#!/bin/bash
# Builds, brings the machines up under a project of this run's own, runs the scenarios, removes it all.
#   ONLY=a,b   some scenarios       MAC=1     this Mac joins as `mini` (needs Rust here)
#   MODEL=1    one conversation with a real model (BLACKBOX_MODEL_URL, BLACKBOX_MODEL)
#   KEEP=1     leave the machines up to look at
#   RIG_PROJECT, RIG_IMAGE   other names for the projects and images, to keep two checkouts apart
set -euo pipefail
cd "$(dirname "$0")/../.."

project="${RIG_PROJECT:-sbnet}-$(date +%H%M%S)-$$"
export RIG_IMAGE="${RIG_IMAGE:-switchboard-rig}"
target="${SWITCHBOARD_RIG_TARGET:-switchboard-rig-target}"
log="$(mktemp)"
export RIG_SUBNET="${RIG_SUBNET:-$((200 + RANDOM % 55))}"
compose() { docker compose -p "$project" -f test/network/compose.yaml "$@"; }
cleanup() {
  if [ -n "${KEEP:-}" ]; then
    echo "kept: docker compose -p $project -f test/network/compose.yaml --profile '*' down -v" >&2
    rm -f "$log"
    return
  fi
  compose --profile '*' down -v --remove-orphans -t 1 >/dev/null 2>&1 || echo "could not remove $project" >&2
  # A failed `up` can finish creating networks after `down` has looked.
  for network in $(docker network ls -q --filter "label=com.docker.compose.project=$project"); do
    docker network rm "$network" >/dev/null
  done
  rm -f "$log"
}
trap cleanup EXIT
trap 'exit 130' INT TERM

step() {
  if ! "$@" >"$log" 2>&1; then
    tail -n 60 "$log"
    exit 1
  fi
}

for volume in switchboard-cargo-registry "$target"; do
  docker volume create "$volume" >/dev/null
done
step docker build --target machine -t "$RIG_IMAGE:machine" test/network
step docker build --target runner -t "$RIG_IMAGE:runner" test/network
[ -n "${MODEL:-}" ] && step docker build --target model -t "$RIG_IMAGE:model" test/network
step compose run --rm -T build

all="rig setup memory pairing found pair-cut pair-kill moved door walls attack life-pause life-cut life-kill upgrade"
all="$all chain chain-cut chain-pause chain-kill chain-ring chain-people chain-long"
[ -n "${MAC:-}" ] && all="$all mac"
[ -n "${MODEL:-}" ] && all="$all model"
wanted="$(echo "${ONLY:-$all}" | tr ',' ' ')"

known="$(compose --profile mac --profile model config --services)"
services=""
profiles=""
for scenario in $wanted; do
  for service in $known; do
    if [ "${service%-*}" = "$scenario" ]; then services="$services $service"; fi
  done
  case "$scenario" in mac | model) profiles="$profiles --profile $scenario" ;; esac
done
if [ -z "$services" ]; then
  echo "no scenario is called ${ONLY:-}" >&2
  exit 1
fi
# shellcheck disable=SC2086
step compose $profiles up -d --no-build $services

only="$(echo $wanted | tr ' ' ',')"
extra=""
[ -n "${MODEL:-}" ] && extra="--model"

if [ -n "${MAC:-}" ]; then
  [ -d /opt/homebrew/opt/rustup/bin ] && PATH="/opt/homebrew/opt/rustup/bin:$PATH"
  export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}"
  cargo build --release --locked -p switchboard
  cargo build --release --locked -p network-tests
  # shellcheck disable=SC2086
  target/release/sb-net run --project "$project" --only "$only" --mac "$PWD/target/release" $extra
else
  # shellcheck disable=SC2086
  compose run --rm -T runner sb-net run --project "$project" --only "$only" $extra
fi
