#!/bin/sh
# Real x86_64 musl sdhcp + dnsmasq renewal, never on the host network.
# Needs privileged Docker; takes about 105 seconds plus image preparation.
# Usage: DOCKER='sudo -n docker' sh scripts/test-sdhcp-renewal.sh
# Evidence stays under .amp/in/orb-backup; the disposable image/container is removed.
set -eu
ROOT="$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)"
mkdir -p "${ROOT}/.amp/in/orb-backup"
out="$(mktemp -d "${ROOT}/.amp/in/orb-backup/sdhcp-renewal.XXXXXX")"
image="alpenglow-sdhcp-test:$$"
container="alpenglow-sdhcp-test-$$"
docker_cmd() { ${DOCKER:-docker} "$@"; }
cleanup() {
  docker_cmd rm -f "${container}-renew" "${container}-rebind" >/dev/null 2>&1 || true
  docker_cmd image rm "${image}" >/dev/null 2>&1 || true
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
echo "sdhcp test evidence: ${out}"
cp "${ROOT}/scripts/lib/sdhcp-option51.patch" "${out}/"
cp "${ROOT}/scripts/test-release-image-acceptance.py" "${out}/acceptance.py"
cp "${ROOT}/system/backends/appliance/scripts/start-sdhcp.sh" "${out}/"
cat > "${out}/Dockerfile" <<'DOCKERFILE'
FROM alpine:3.21
RUN apk add --no-cache gcc musl-dev make curl tar patch dnsmasq iproute2 tcpdump python3
WORKDIR /test
RUN curl -fsSL https://dl.2f30.org/releases/sdhcp-0.1.tar.gz -o sdhcp.tar.gz && \
    echo '08e43f3d540f62ba9b4a72774fee39074d81f272955c84dd283d8fbaef44deed  sdhcp.tar.gz' | sha256sum -c - && \
    tar -xzf sdhcp.tar.gz
COPY sdhcp-option51.patch verify-width.c verify-retries.c network.sh verify-packets.py acceptance.py /test/
RUN cd sdhcp-0.1 && patch -p1 < /test/sdhcp-option51.patch && \
    make CC=gcc CFLAGS='-Os -D_BSD_SOURCE' LDFLAGS='-static -s'
RUN gcc -Os -D_BSD_SOURCE -static -o verify-width verify-width.c \
    sdhcp-0.1/util/strlcpy.c sdhcp-0.1/util/eprintf.c && ./verify-width
RUN gcc -Os -D_BSD_SOURCE -static -o verify-retries verify-retries.c \
    sdhcp-0.1/util/strlcpy.c sdhcp-0.1/util/eprintf.c && \
    ./verify-retries | grep 'PASS: lease expiry' && \
    FAIL_RENEWAL=1 ./verify-retries | grep 'PASS: lease expiry after a failed renewal'
DOCKERFILE
cat > "${out}/verify-width.c" <<'C'
#define main sdhcp_main
#include "sdhcp-0.1/sdhcp.c"
#undef main
#include <assert.h>
int main(void)
{
    unsigned char sent[6] = {0};
    unsigned char lease[] = {0x12, 0x34, 0x56, 0x78};
    Bootp offer = {0};
    unsigned char *p;
    assert(sizeof(unsigned long) == 8);
    assert(sizeof(t1) == 4);
    t1 = 0x12345678;
    p = hnoptput(sent, ODlease, t1, sizeof(t1));
    assert(p == sent + 6 && sent[0] == 51 && sent[1] == 4);
    assert(memcmp(sent + 2, lease, 4) == 0);
    p = optput(offer.optdata, ODlease, lease, sizeof(lease));
    *p = OBend;
    t1 = 0;
    optget(&offer, &t1, ODlease, sizeof(t1));
    assert(ntohl(t1) == 0x12345678);
    puts("x86_64 musl: option51 send length=4, receive width=4, value=0x12345678");
    return 0;
}
C
# Run the client through a long lease with a simulated clock. Deliver one
# unrelated offer, then drop every renewal and rebinding response.
# Repeat with a send error partway through renewal; all deadlines must hold.
cat > "${out}/verify-retries.c" <<'C'
#define main sdhcp_main
#define fork test_fork
#define clock_gettime test_clock
#define poll test_poll
#define sendto test_send
#define recvfrom test_receive
#include "sdhcp-0.1/sdhcp.c"
#undef main
#include <assert.h>

static int elapsed, replies, requests;
pid_t test_fork(void) { return 0; }
int test_clock(clockid_t id, struct timespec *ts)
{
    ts->tv_sec = elapsed / 1000;
    ts->tv_nsec = (elapsed % 1000) * 1000000L;
    return 0;
}
int test_poll(struct pollfd *fds, nfds_t n, int timeout)
{
    if (replies < 2) return 1;
    assert(timeout > 0);
    if (replies == 2) {
        elapsed += 30000;
        return 1;
    }
    elapsed += timeout;
    return 0;
}
ssize_t test_receive(int fd, void *data, size_t n, int flags, struct sockaddr *addr, socklen_t *len)
{
    Bootp *packet = data;
    unsigned char *p = hnoptput(packet->optdata, ODtype, replies++ == 1 ? DHCPack : DHCPoffer, 1);
    p = hnoptput(p, ODserverid, 0xc0000201, 4);
    p = hnoptput(p, ODlease, 960, 4);
    p = hnoptput(p, ODrenewaltime, 120, 4);
    p = hnoptput(p, ODrebindingtime, 720, 4);
    *p = OBend;
    return sizeof *packet;
}
ssize_t test_send(int fd, const void *data, size_t n, int flags, const struct sockaddr *addr, socklen_t len)
{
    static const int seconds[] = {120, 420, 570, 645, 705, 720, 840, 900, 960};
    static int send_failed;
    unsigned char type = 0;
    if (replies < 2) return n;
    optget((Bootp *)data, &type, ODtype, 1);
    assert(elapsed == seconds[requests++] * 1000);
    if (elapsed == 960000) {
        assert(type == DHCPdiscover);
        puts(send_failed ? "PASS: lease expiry after a failed renewal" :
             "PASS: lease expiry after five unicast and three broadcast requests");
        exit(0);
    }
    assert(type == DHCPrequest);
    assert(ntohl(((const struct sockaddr_in *)addr)->sin_addr.s_addr) ==
           (elapsed < 720000 ? 0xc0000201 : INADDR_BROADCAST));
    if (elapsed == 420000 && getenv("FAIL_RENEWAL")) {
        send_failed = 1;
        elapsed += 1000; /* Time spent sending must not shift the next retry. */
        errno = ENETUNREACH;
        return -1;
    }
    return n;
}
int main(void)
{
    iflag = dflag = 0;
    run();
    return 1;
}
C
cat > "${out}/network.sh" <<'NETWORK'
#!/bin/sh
set -eu
[ "$(uname -m)" = x86_64 ]
/test/verify-width
dnsmasq --version | head -n 1
ip netns add server
ip netns add client
ip link add server0 type veth peer name client0
ip link set server0 netns server
ip link set client0 netns client
ip -n server link set lo up
ip -n client link set lo up
ip -n server addr add 192.0.2.1/24 dev server0
ip -n server link set server0 up
ip -n client link set client0 up
# Match the appliance kernel policy even before there is a lease.
ip netns exec client sysctl -qw net.ipv4.conf.all.rp_filter=2
ip netns exec server tcpdump -U -i server0 -w /evidence/renewal.pcap 'udp port 67 or udp port 68' > /evidence/tcpdump.log 2>&1 &
capture=$!
start_server() {
  ip netns exec server dnsmasq --keep-in-foreground --conf-file=/dev/null --user=root \
    --interface=server0 --bind-interfaces --port=0 --dhcp-authoritative \
    --dhcp-range=192.0.2.20,192.0.2.20,255.255.255.0,120s \
    --dhcp-option=option:router,192.0.2.1 --dhcp-option=option:dns-server,192.0.2.1 \
    --dhcp-leasefile=/evidence/leases --pid-file=/evidence/dnsmasq.pid \
    --log-dhcp --log-facility=/evidence/dnsmasq.log >> /evidence/dnsmasq-stderr.log 2>&1 &
  server=$!
}
start_server
cat > /evidence/lease-hook <<'HOOK'
#!/bin/sh
echo "$SERVER" >> /evidence/bound-events
HOOK
chmod 755 /evidence/lease-hook
sleep 1
kill -0 "${capture}" "${server}"
ln -s /test/sdhcp-0.1/sdhcp /usr/sbin/sdhcp
ip netns exec client sh /evidence/start-sdhcp.sh client0 -d -e /evidence/lease-hook > /evidence/sdhcp.log 2>&1
ip -n client route show default | grep -qx 'default via 192.0.2.1 dev client0 *'
! ip -n client route show default | grep -q 'metric 32760' || exit 1
expected=192.0.2.1
count=0
if [ "$1" = rebind ]; then
  # Leave the original IP reachable at T1 so tcpdump sees the unanswered
  # unicast, then let another DHCP server take over the lease before T2.
  kill "${server}"
  wait "${server}" || true
  sleep 75
  count=75
  expected=192.0.2.2
  ip -n server addr del 192.0.2.1/24 dev server0
  ip -n server addr add "$expected/24" dev server0
  start_server
fi
# Observe the real half-lease renewal without accelerating the clock.
while [ "${count}" -lt 125 ]; do
  # Wait for libpcap to flush the renewal too, not just the client hook.
  if [ -f /evidence/bound-events ] && [ "$(wc -l < /evidence/bound-events)" -ge 2 ] &&
    python3 /test/verify-packets.py /evidence/renewal.pcap "$1" > /evidence/packets.log 2>&1; then
    break
  fi
  sleep 1
  count=$((count + 1))
done
[ -f /evidence/bound-events ] && [ "$(wc -l < /evidence/bound-events)" -ge 2 ] || {
  echo 'DHCP client did not complete the second lease hook before timeout' >&2
  exit 1
}
kill -INT "${capture}"
wait "${capture}"
python3 /test/verify-packets.py /evidence/renewal.pcap "$1"
[ "$(sed -n '2p' /evidence/bound-events)" = "$expected" ]
NETWORK
cat > "${out}/verify-packets.py" <<'PY'
from pathlib import Path
import sys
from acceptance import check_renewal

if not check_renewal(Path(sys.argv[1]), rebind=sys.argv[2] == "rebind"):
    sys.exit("missing matching DHCP ACK before expiry")
print(f"PASS: {sys.argv[2]} request fields, four-byte option51 and matching ACK before expiry")
PY
# Host networking is used only to fetch build dependencies (orb Docker bridge
# forwarding can be disabled). DHCP itself runs below with --network none.
if docker_cmd build --force-rm --network host --platform linux/amd64 -t "${image}" "${out}" > "${out}/build.log" 2>&1; then
  cat "${out}/build.log"
else
  cat "${out}/build.log" >&2
  exit 1
fi
# No external network exists during DHCP; both veth ends live inside this
# disposable container. The timeout also bounds failure when DHCP never binds.
scenario() {
  dir="${out}/$1"
  mkdir "$dir"
  cp "${out}/start-sdhcp.sh" "$dir/"
  if docker_cmd run --rm --name "${container}-$1" --platform linux/amd64 --privileged --network none \
    -v "${dir}:/evidence" "${image}" timeout -s KILL 165 sh /test/network.sh "$1" > "$dir/network.log" 2>&1; then
    cat "$dir/network.log"
  else
    cat "$dir/network.log" "$dir/dnsmasq-stderr.log" >&2
    return 1
  fi
}
scenario renew &
renew_pid=$!
scenario rebind
wait "$renew_pid"
