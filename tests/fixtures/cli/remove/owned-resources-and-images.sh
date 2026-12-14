#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$*" >>"$DECUNE_FAKE_COMMAND_LOG"

if [ "${1:-}" = ps ]; then
  case "$*" in
    *"--filter volume=state-volume "*)
      if [ -n "${DECUNE_FAKE_VOLUME_HOLDER:-}" ]; then
        echo outside
      fi
      exit 0
      ;;
    *"--filter volume="*) exit 0 ;;
  esac
  if grep -q '^rm --force --volumes compose-sidecar-id$' "$DECUNE_FAKE_COMMAND_LOG"; then
    exit 0
  fi
  case "$*" in
    *"label=decune.workspace_id=123456abcdef"*) exit 0 ;;
    *"label=decune.managed=true"*)
      printf 'standalone-id\n'
      printf 'compose-primary-id\n'
      exit 0
      ;;
    *"label=com.docker.compose.project=compose-owned"*)
      printf 'compose-primary-id\n'
      printf 'compose-sidecar-id\n'
      exit 0
      ;;
    *"label=com.docker.compose.project=state-owned"*)
      exit 0
      ;;
  esac
fi

if [ "${1:-}" = container ] && [ "${2:-}" = inspect ]; then
  shift 2
  case "$*" in
    "standalone-id compose-primary-id")
      printf '[{"Id":"standalone-id","Name":"/standalone","Config":{"Labels":{"decune.managed":"true","decune.workspace_id":"aaaaaaaaaaaa","decune.workspace":"/work/standalone-one"}},"State":{"Running":true}},{"Id":"compose-primary-id","Name":"/compose-owned-app-1","Config":{"Labels":{"decune.managed":"true","decune.workspace_id":"bbbbbbbbbbbb","decune.workspace":"/work/compose-one","com.docker.compose.project":"compose-owned","com.docker.compose.service":"app"}},"State":{"Running":true}}]\n'
      exit 0
      ;;
    "compose-primary-id compose-sidecar-id")
      printf '[{"Id":"compose-primary-id","Name":"/compose-owned-app-1","Config":{"Labels":{"decune.managed":"true","decune.workspace_id":"bbbbbbbbbbbb","com.docker.compose.project":"compose-owned"}},"State":{"Running":true}},{"Id":"compose-sidecar-id","Name":"/compose-owned-db-1","Mounts":[{"Type":"volume","Name":"shared-volume","Destination":"/shared"},{"Type":"volume","Name":"compose-volume","Destination":"/data"}],"Config":{"Labels":{"com.docker.compose.project":"compose-owned","com.docker.compose.service":"db"}},"State":{"Running":true}}]\n'
      exit 0
      ;;
  esac
fi

if [ "${1:-}" = volume ] && [ "${2:-}" = ls ]; then
  case "$*" in
    *"label=decune.workspace_id=bbbbbbbbbbbb"* | *"label=decune.workspace_id=123456abcdef"*) exit 0 ;;
    *"label=decune.managed=true"*)
      printf 'standalone-volume\nshared-volume\n'
      exit 0
      ;;
    *"label=com.docker.compose.project=compose-owned"*)
      printf 'compose-volume\n'
      exit 0
      ;;
    *"label=com.docker.compose.project=state-owned"*)
      printf 'state-volume\n'
      exit 0
      ;;
  esac
fi

if [ "${1:-}" = volume ] && [ "${2:-}" = inspect ]; then
  if [ "$*" = 'volume inspect -- shared-volume' ] || [ "$*" = 'volume inspect -- standalone-volume' ]; then
    printf '[{"Name":"%s","Labels":{"decune.managed":"true","decune.workspace_id":"aaaaaaaaaaaa"}}]\n' "$4"
  elif [ "$3" = -- ]; then
    printf '[{"Name":"%s"}]\n' "$4"
  else
    printf '[{"Name":"standalone-volume","Labels":{"decune.managed":"true","decune.workspace_id":"aaaaaaaaaaaa"}},{"Name":"shared-volume","Labels":{"decune.managed":"true","decune.workspace_id":"aaaaaaaaaaaa"}}]\n'
  fi
  exit 0
fi

if [ "${1:-}" = network ] && [ "${2:-}" = ls ]; then
  case "$*" in
    *"label=com.docker.compose.project=compose-owned"*)
      printf 'compose-network\n'
      exit 0
      ;;
    *"label=com.docker.compose.project=state-owned"*)
      printf 'state-network\n'
      exit 0
      ;;
  esac
fi

if [ "${1:-}" = image ] && [ "${2:-}" = ls ]; then
  reference="${*: -1}"
  case "$reference" in
    decune/standalone-one-aaaaaaaaaaaa:*)
      printf '{"Repository":"decune/standalone-one-aaaaaaaaaaaa","Tag":"hash1"}\n'
      exit 0
      ;;
    decune/compose-one-bbbbbbbbbbbb:*)
      printf '{"Repository":"decune/compose-one-bbbbbbbbbbbb","Tag":"hash2"}\n'
      exit 0
      ;;
  esac
  exit 0
fi

if [ "${1:-}" = stop ]; then
  exit 0
fi
if [ "${1:-}" = rm ]; then
  exit 0
fi
if [ "${1:-}" = volume ] && [ "${2:-}" = rm ]; then
  exit 0
fi
if [ "${1:-}" = network ] && [ "${2:-}" = rm ]; then
  if [ -n "${DECUNE_FAKE_NETWORK_FAILURE:-}" ] && [ "$3" = compose-network ]; then
    echo 'network removal failed' >&2
    exit 1
  fi
  if [ -n "${DECUNE_FAKE_SHARED_NETWORK:-}" ] && [ "$3" = compose-network ] &&
    ! grep -q '^rm --force --volumes standalone-id$' "$DECUNE_FAKE_COMMAND_LOG"; then
    echo 'network has active endpoints' >&2
    exit 1
  fi
  exit 0
fi
if [ "${1:-}" = image ] && [ "${2:-}" = rm ]; then
  exit 0
fi

echo "unexpected fake docker command: $*" >&2
exit 91
