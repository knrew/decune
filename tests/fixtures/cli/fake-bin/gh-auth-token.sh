#!/bin/sh
if [ "$1" = auth ] && [ "$2" = token ]; then
  if [ -n "${DECUNE_TEST_GH_CALLS:-}" ]; then
    printf 'token\n' >>"$DECUNE_TEST_GH_CALLS"
  fi
  printf 'github-test-secret\n'
  exit 0
fi
exit 91
