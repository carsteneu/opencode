#!/usr/bin/env bash
# Sandbox proof command for .yesmem/verify.yaml (see that file for why the
# root test script is not usable). Installed deps are gitignored, so the
# fresh clone needs bun install before the core suite can run.
set -e
bun install --frozen-lockfile
cd packages/core
bun run test
