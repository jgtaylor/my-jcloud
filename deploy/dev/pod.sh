#!/bin/sh
# Local development pod lifecycle (see README.md).
#
#   sh deploy/dev/pod.sh up      # build + start all three services in one pod
#   sh deploy/dev/pod.sh down    # stop + remove the pod (volumes persist)
#   sh deploy/dev/pod.sh logs    # follow logs for all pod containers
#   sh deploy/dev/pod.sh status  # pod + container state
#
# This wraps `podman-compose` (the python tool; `podman compose` /
# Docker Compose cannot create pods) with the pod flags that make the
# pod actually share a network namespace:
#   --pod-args  --infra-name=jcloud-dev-infra --publish 8443:443 --publish 2222:2222
# (podman-compose's default `--infra=false --share=` isolates every
# container; host ports are discarded when services use
# `network_mode: container:`, so they are published on the pod.)
set -eu

dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
cd "$dir"

# One argument: podman pod create flags. Host ports are published on
# the pod itself (service-level ports are discarded with
# `network_mode: container:`).
pod_flags='--infra-name=jcloud-dev-infra --publish 8443:443 --publish 2222:2222'
# Run podman-compose against compose.yml with the shared pod flags (host
# ports are published on the infra pod, see above); subcommand and extra
# arguments pass through unchanged (up, down, logs, …).
compose() {
    podman-compose --pod-args="$pod_flags" -p jcloud-dev -f "$PWD/compose.yml" "$@"
}

case "${1:-up}" in
    up)
        if [ ! -f authelia/config/configuration.yml ]; then
            sh ./setup.sh
        fi
        # Recreate from scratch: podman-compose reuses existing
        # containers by name instead of recreating changed ones.
        # Named volumes persist, so data survives.
        "$0" down >/dev/null 2>&1 || true
        compose up -d --build
        ;;
    down)
        podman-compose -p jcloud-dev -f "$PWD/compose.yml" down 2>/dev/null || true
        podman pod rm -f pod_jcloud-dev 2>/dev/null || true
        ;;
    logs) podman-compose -p jcloud-dev -f "$PWD/compose.yml" logs -f ;;
    status)
        podman pod ps
        podman ps --format '{{.Names}} {{.Status}} {{.Ports}}' --filter name=jcloud-dev
        ;;
    *) echo "usage: $0 {up|down|logs|status}" >&2; exit 2 ;;
esac
