#!/usr/bin/env bash
# Build a photoview binary for Ubuntu 24.04 using Docker.
#
#   deploy/build-ubuntu.sh            # x86_64 server (default)
#   deploy/build-ubuntu.sh arm64      # ARM server (e.g. Raspberry Pi 5, Ampere)
#
# Output: dist/linux-<arch>/photoview
# The server needs: sudo apt install libheif1 libheif-plugin-libde265
set -euo pipefail

arch="${1:-amd64}"
case "$arch" in
  amd64 | arm64) ;;
  *) echo "usage: $0 [amd64|arm64]" >&2; exit 1 ;;
esac

cd "$(dirname "$0")/.."
docker buildx build \
  --platform "linux/$arch" \
  -f deploy/ubuntu-24.04.Dockerfile \
  --output "type=local,dest=dist/linux-$arch" \
  .
echo "Built dist/linux-$arch/photoview"
