#!/bin/sh
set -eu
for arg; do
  if [ "$arg" = "https://github.com/knrew/decune/releases/latest/download/install.sh" ]; then
    echo 'echo started'
    exit "$DECUNE_TEST_CURL_EXIT"
  fi
done
exit 64
