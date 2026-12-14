#!/usr/bin/env bash
set -euo pipefail

printf '%s\n' "$*" >>"$DECUNE_FAKE_COMMAND_LOG"
case "$*" in
  "ps "*"label=decune.managed=true"*) echo later ;;
  "ps "*"volume=busy"*) ;;
  "ps "*"volume=shared"*)
    if ! grep -q '^rm --force --volumes later$' "$DECUNE_FAKE_COMMAND_LOG"; then
      echo later
    fi
    ;;
  "container inspect later")
    echo '[{"Id":"later","Name":"/later","Config":{"Labels":{"decune.managed":"true","decune.workspace_id":"bbbbbbbbbbbb"}},"Mounts":[{"Type":"volume","Name":"shared"}]}]'
    ;;
  "volume ls "*"label=decune.managed=true"*) printf 'busy\nshared\n' ;;
  "volume inspect busy shared")
    echo '[{"Name":"busy","Labels":{"decune.managed":"true","decune.workspace_id":"aaaaaaaaaaaa"}},{"Name":"shared","Labels":{"decune.managed":"true","decune.workspace_id":"aaaaaaaaaaaa"}}]'
    ;;
  "volume inspect -- busy" | "volume inspect -- shared")
    labels='{"decune.managed":"true","decune.workspace_id":"aaaaaaaaaaaa"}'
    if [[ $4 == shared ]]; then
      if [[ -n ${DECUNE_FAKE_INSPECT_ERROR:-} ]]; then
        printf '%s\n' "$DECUNE_FAKE_INSPECT_ERROR" >&2
        exit 1
      fi
      labels=${DECUNE_FAKE_SHARED_LABELS:-$labels}
    fi
    printf '[{"Name":"%s","Labels":%s}]\n' "$4" "$labels"
    ;;
  "stop --time 10 later" | "rm --force --volumes later") ;;
  "volume rm --force busy")
    echo 'Error response from daemon: remove busy: volume is in use - [outside]' >&2
    exit 1
    ;;
  "volume rm --force shared")
    if ! grep -q '^rm --force --volumes later$' "$DECUNE_FAKE_COMMAND_LOG"; then
      echo 'Error response from daemon: remove shared: volume is in use - [later]' >&2
      exit 1
    fi
    if [[ -n ${DECUNE_FAKE_VOLUME_ERROR:-} ]]; then
      printf '%s\n' "$DECUNE_FAKE_VOLUME_ERROR" >&2
      exit 1
    fi
    ;;
  *)
    echo "unexpected fake docker command: $*" >&2
    exit 91
    ;;
esac
