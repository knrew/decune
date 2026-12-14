#!/bin/sh
set -eu
if [ "${1:-}" = compose ] && [ -n "${DECUNE_FAKE_COMPOSE_CAPABILITIES:-}" ]; then
  # shellcheck disable=SC1090
  . "$DECUNE_FAKE_COMPOSE_CAPABILITIES"
fi
if [ "${1:-}" = compose ]; then
  case " $* " in
    *" config --format json "*)
      if [ "$DECUNE_FAKE_COMPOSE_FAILURE" = config ]; then
        echo 'cannot read compose config' >&2
        exit 1
      fi
      printf '{"volumes":{"shared":{"name":"external-data","external":true},"cache":{"name":"existing-cache"},"unused":{"name":"unmounted-external","external":true}}}\n'
      exit 0
      ;;
    *" down "*)
      printf 'compose down\n' >>"$DECUNE_FAKE_COMMAND_LOG"
      if [ "$DECUNE_FAKE_COMPOSE_FAILURE" = down ]; then
        echo 'compose down failed' >&2
        exit 1
      fi
      exit 0
      ;;
  esac
fi
if [ "${1:-}" = ps ]; then
  case "$*" in
    *"label=com.docker.compose.project="* | *"--filter volume="*) exit 0 ;;
  esac
  count=0
  if [ -f "$DECUNE_FAKE_PS_COUNT" ]; then
    count=$(cat "$DECUNE_FAKE_PS_COUNT")
  fi
  count=$((count + 1))
  printf '%s' "$count" >"$DECUNE_FAKE_PS_COUNT"
  if [ "$count" -eq 1 ]; then
    exit 0
  fi
  printf 'old-image-id\n'
  exit 0
fi
if [ "${1:-}" = container ] && [ "${2:-}" = inspect ]; then
  printf '[{"Id":"old-image-id","Name":"/old-image","Mounts":[{"Type":"volume","Name":"external-data"}],"Image":"alpine:3.20","Config":{"Env":[],"Labels":{"decune.managed":"true","decune.workspace_id":"workspace","decune.config_hash":"old-hash","devcontainer.config_file":".devcontainer/devcontainer.json"}},"State":{"Running":true}}]\n'
  exit 0
fi
if [ "${1:-}" = stop ]; then
  printf 'docker %s\n' "$*" >>"$DECUNE_FAKE_COMMAND_LOG"
  exit 0
fi
if [ "${1:-}" = rm ]; then
  printf 'docker %s\n' "$*" >>"$DECUNE_FAKE_COMMAND_LOG"
  exit 0
fi
if [ "${1:-}" = volume ] && [ "${2:-}" = ls ]; then
  case "$*" in
    *"label=decune.managed=true"*)
      printf 'external-data\nexisting-cache\n'
      if [ -z "$DECUNE_FAKE_COMPOSE_FAILURE" ] && [ ! -f "$DECUNE_FAKE_COMMAND_LOG" ]; then
        printf 'replaced-data\n'
      fi
      ;;
    *"label=com.docker.compose.project="*) printf 'existing-cache\n' ;;
  esac
  exit 0
fi
if [ "${1:-}" = volume ] && [ "${2:-}" = inspect ]; then
  if [ "$4" = replaced-data ] && [ ! -f "$DECUNE_FAKE_COMMAND_LOG" ]; then
    printf '[{"Name":"replaced-data","Labels":{"decune.managed":"true","decune.workspace_id":"%s"}}]\n' "$DECUNE_FAKE_WORKSPACE_ID"
    exit 0
  fi
  printf '[{"Name":"%s"}]\n' "$4"
  exit 0
fi
if [ "${1:-}" = volume ] && [ "${2:-}" = rm ]; then
  printf '%s\n' "$*" >>"$DECUNE_FAKE_COMMAND_LOG"
  exit 0
fi
if [ "${1:-}" = network ] && [ "${2:-}" = ls ]; then
  exit 0
fi
echo "unexpected fake docker command: $*" >&2
exit 91
