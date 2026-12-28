#!/usr/bin/env bash
# Runs all tests on Ubuntu in Docker, with uncommitted changes. The container is limited so that the
# computer stays usable. BATTLE_SECONDS and BATTLE_SEED change the test with random edits.
set -euo pipefail
cd "$(dirname "$0")/../.."
source=$(mktemp -d)
trap 'rm -rf "$source"' EXIT
git ls-files -co --exclude-standard -z | xargs -0 tar cf - | tar xf - -C "$source"
docker build -q -t cachew-e2e tests/ubuntu
docker run --rm -e BATTLE_SECONDS -e BATTLE_SEED --cpus=6 --memory=6g -v "$source:/src:ro" cachew-e2e /src/tests/ubuntu/inside.sh
