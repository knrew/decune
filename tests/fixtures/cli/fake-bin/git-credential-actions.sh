#!/bin/sh
set -eu
[ "$1" = credential ] || exit 1
cat >/dev/null
printf '%s\n' "$2" >>"$GIT_ACTIONS"
if [ "$2" = fill ]; then
  printf 'username=octo\npassword=test-secret\n'
fi
