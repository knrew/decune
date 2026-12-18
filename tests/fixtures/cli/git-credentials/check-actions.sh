#!/bin/sh
set -eu
helper=/run/decune/git-credential-decune
if [ "$1" = off ]; then
  test ! -e "$helper"
  helper=./helper-from-enabled-run
  for action in get store erase; do
    if output=$(printf 'protocol=https\nhost=example.test\n\n' | "$helper" "$action" 2>&1); then
      exit 1
    fi
    echo "$output" | grep -q 'Git HTTPS credential forwarding is disabled'
  done
else
  cp "$helper" ./helper-from-enabled-run
  result=$(printf 'protocol=https\nhost=example.test\n\n' | "$helper" get)
  echo "$result" | grep -qx 'username=octo'
  for action in store erase; do
    output=$(printf 'protocol=https\nhost=example.test\n%s\n\n' "$result" | "$helper" "$action")
    test -z "$output"
  done
fi
echo checked
