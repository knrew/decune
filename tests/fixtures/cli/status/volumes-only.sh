#!/bin/sh
case "$*" in
  "ps --all --filter label=decune.managed=true --format {{.ID}}") exit 0 ;;
  "volume ls --filter label=decune.managed=true --format {{.Name}}") printf '%s\n' cache data ;;
  "volume inspect cache data")
    cat <<'EOF'
[
  {"Name":"cache","Labels":{"decune.managed":"true","decune.workspace_id":"aaaaaaaaaaaa","decune.workspace":"/deleted/workspace"}},
  {"Name":"data","Labels":{"decune.managed":"true","decune.workspace_id":"bbbbbbbbbbbb"}}
]
EOF
    ;;
  *) exit 64 ;;
esac
