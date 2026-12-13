#!/bin/sh
set -eu
out=
url=
proto=
redirect=
while [ "$#" -gt 0 ]; do
  case "$1" in
    -o)
      out="$2"
      shift 2
      ;;
    --proto)
      proto="$2"
      shift 2
      ;;
    --proto-redir)
      redirect="$2"
      shift 2
      ;;
    -*)
      shift
      ;;
    *)
      url="$1"
      shift
      ;;
  esac
done
if [ "$proto" != '=https' ] || [ "$redirect" != '=https' ]; then
  echo "curl must restrict downloads and redirects to HTTPS" >&2
  exit 64
fi
printf '%s\n' "$url" >>"$HOME/downloads"
case "$url" in
  */SHA256SUMS) printf '%s\n' "$DECUNE_TEST_SUMS" >"$out" ;;
  *.tar.gz) printf '%s\n' archive >"$out" ;;
  *) exit 64 ;;
esac
