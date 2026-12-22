#!/bin/bash
# Liveness probe for the compose healthchecks: GET /status.php on
# loopback and require a 2xx status line. Uses bash /dev/tcp so the
# runtime image needs no curl/wget (and /bin/sh is dash, which has
# no /dev/tcp).
set -u
exec 3<>/dev/tcp/127.0.0.1/8080 || exit 1
printf 'GET /status.php HTTP/1.0\r\n\r\n' >&3
IFS= read -r line <&3
case "$line" in
  HTTP/*2[0-9][0-9]*) exit 0 ;;
  *) exit 1 ;;
esac
