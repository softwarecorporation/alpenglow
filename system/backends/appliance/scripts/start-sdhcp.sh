#!/bin/sh
# With loose reverse-path filtering, the first OFFER needs a return route
# before the interface has an address. Keep filtering on and remove only
# the fallback we added when sdhcp forks after binding, or exits on error.
iface=$1
shift
if /bin/busybox route add default dev "$iface" metric 32760; then
  trap '/bin/busybox route del default dev "$iface" metric 32760' EXIT
fi
/usr/sbin/sdhcp "$@" "$iface"
