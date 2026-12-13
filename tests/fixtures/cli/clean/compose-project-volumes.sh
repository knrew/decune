#!/usr/bin/env bash
set -euo pipefail

case "$*" in
  "ps "* | "volume ls --filter label=decune.managed=true "*) exit 0 ;;
  "volume ls --filter label=com.docker.compose.project=saved-project "*)
    phase=discovery
    if [ -f "$DECUNE_FAKE_LOOKUP" ]; then
      phase=recheck
    fi
    touch "$DECUNE_FAKE_LOOKUP"
    if [ "${DECUNE_FAKE_FAIL_ON:-}" = "$phase" ]; then
      echo "lookup failed on $phase" >&2
      exit 1
    fi
    if [ "$phase" = recheck ]; then
      printf 'project-data\n'
    fi
    ;;
  *)
    echo "unexpected fake docker command: $*" >&2
    exit 91
    ;;
esac
