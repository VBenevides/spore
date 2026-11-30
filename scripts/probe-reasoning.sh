#!/usr/bin/env bash
# Probe one explicit reasoning level against a configured provider.
#
# Usage: scripts/probe-reasoning.sh [LEVEL] [MODEL] [PROVIDER]
# Default: medium deepseek-v4.1-flash opencode-go
#
# This makes one real provider request and may incur usage. Authenticate first
# with /login or `spore-server login`. The script passes the level verbatim: a
# model that does not advertise it must fail instead of being clamped.
set -euo pipefail

level=${1:-medium}
model=${2:-deepseek-v4.1-flash}
provider=${3:-opencode-go}
bin=${SPORE_BIN:-spore}

if ! command -v "$bin" >/dev/null 2>&1; then
  echo "missing $bin; run make install or set SPORE_BIN" >&2
  exit 2
fi
if [[ ! -s ${HOME}/.spore/auth/auth.json ]]; then
  echo "missing ${HOME}/.spore/auth/auth.json; authenticate with /login first" >&2
  exit 2
fi

printf 'Reply with exactly OK. Do not call tools.\n' |
  "$bin" --plain \
    --profile yolo \
    --permission-mode yolo \
    --tools-profile bare \
    --no-auto-resume \
    --no-adhd \
    --no-delegate \
    --act \
    --backend none \
    --provider "$provider" \
    --model "$model" \
    --thinking-level "$level"
