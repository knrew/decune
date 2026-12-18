#!/bin/sh
set -eu
if [ "${1:-}" = image ] && [ "${2:-}" = inspect ] &&
  { [ "${3:-}" = "$DECUNE_TEST_MISSING_IMAGE_ID" ] || [ "${3:-}" = "${DECUNE_TEST_MISSING_IMAGE_TAG:-}" ]; }; then
  echo "Error response from daemon: No such image: $3" >&2
  exit 1
fi
PATH=${PATH#*:} exec docker "$@"
