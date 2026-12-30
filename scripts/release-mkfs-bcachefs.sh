#!/bin/sh
set -eu

# Ubuntu 26.04 dropped bcachefs-tools. Expose only the release image's loop device.
for device do :; done
printf '%s\n' "${device:-}" | grep -Eq '^/dev/loop[0-9]+(p[0-9]+)?$' || {
  echo 'release formatter requires a loop device or partition' >&2
  exit 1
}
# Oil also pulls this tag for ARM. Format the host loop device natively.
exec docker run --rm --platform linux/amd64 --device "$device" alpine:3.23 sh -ec \
  'apk add --no-cache bcachefs-tools >/dev/null; exec mkfs.bcachefs "$@"' sh "$@"
