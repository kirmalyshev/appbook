#!/bin/sh
# usage: clean.sh — run the repository's own non-interactive cleanup from the main checkout.
# agent-fleet sets AGENT_FLEET_CLEAN=daily or pressure; appbook has one safe cleanup pass for both.
set -eu
cd -- "$(dirname "$0")/.."
exec ./dev clean --yes
