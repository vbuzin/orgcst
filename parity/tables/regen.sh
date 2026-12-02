#!/bin/sh
# Rewrites src/operation/tables/emacs.json: what each case of cases.el leaves, from the pinned
# Org image the parity harness builds (parity/parity.sh). Needs Docker.
set -eu
HERE=$(CDPATH= cd -- "$(dirname "$0")" && pwd)
IMAGE=org-parity:10814296c776
docker run --rm -v "$HERE":/work:ro -w /work --entrypoint emacs "$IMAGE" \
    -Q --batch --load /work/cases.el 2>/dev/null \
    > "$HERE/../../src/operation/tables/emacs.json"
