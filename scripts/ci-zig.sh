#!/bin/sh
# CI: validate Zig code compiles and passes tests
set -eu

REPO_ROOT="$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)"
cd "${REPO_ROOT}"

fail() { printf 'ci-zig: %s\n' "$1" >&2; exit 1; }

if ! command -v zig >/dev/null 2>&1; then
  echo "ci-zig: zig not installed, skipping"
  exit 0
fi

ZIG_VERSION="$(zig version 2>&1)"
echo "ci-zig: zig ${ZIG_VERSION}"
case "${ZIG_VERSION}" in
  0.1[5-9].*|0.[2-9][0-9].*) ;;
  *) fail "zig >= 0.15 required (got ${ZIG_VERSION})" ;;
esac

# standardOptimizeOption exposes -Drelease=true in Zig 0.14+.
RELEASE_FLAG="-Drelease=true"
echo "ci-zig: using ${RELEASE_FLAG}"

# Build alpenglow-ctl (multicall kernel/net/pressure/zram daemons)
echo "ci-zig: building alpenglow-ctl..."
(cd "${REPO_ROOT}/system/alpenglow-ctl" && zig build ${RELEASE_FLAG} -Dtarget=x86_64-linux-musl) 2>&1
echo "ci-zig: alpenglow-ctl built OK"

echo "ci-zig: running alpenglow-ctl tests..."
(cd "${REPO_ROOT}/system/alpenglow-ctl" && zig build test ${RELEASE_FLAG}) 2>&1
echo "ci-zig: alpenglow-ctl tests OK"

# Run the installed x86_64 Linux applet without requiring a writable cgroup tree.
if [ "$(uname -s)" = Linux ] && [ "$(uname -m)" = x86_64 ]; then
  echo "ci-zig: checking kernelctl dry runs..."
  bin="${REPO_ROOT}/system/alpenglow-ctl/zig-out/bin"
  kernelctl="${bin}/alpenglow-kernelctl"
  tmp="$(mktemp -d)"
  trap 'rm -rf "${tmp}"' EXIT INT TERM
  group="kernelctl-ci-$$"
  printf '{"profile":"ci","groups":[{"path":"alpenglow/%s","cpu_weight":100}],"sysctl":{"kernel.alpenglow_ci":"1"}}\n' "${group}" > "${tmp}/policy.json"

  "${kernelctl}" apply --dry-run --policy "${tmp}/policy.json" --runtime-state "${tmp}/new/state.env" 2>"${tmp}/err" || fail "kernelctl apply failed: $(cat "${tmp}/err")"
  [ ! -s "${tmp}/err" ] || fail "successful kernelctl apply wrote to stderr: $(cat "${tmp}/err")"
  [ ! -e "${tmp}/new" ] || fail 'dry-run created the runtime-state directory'
  printf 'keep\n' > "${tmp}/state.env"
  "${bin}/alpenglow-ctl" kernel --policy "${tmp}/policy.json" --runtime-state "${tmp}/state.env" --dry-run
  for policy in "${REPO_ROOT}"/system/backends/appliance/kernel-policy-*.json; do
    "${kernelctl}" apply --dry-run --policy "${policy}" --runtime-state "${tmp}/state.env"
  done
  # Use a PID above Linux pid_max so a regression cannot move a real process.
  "${kernelctl}" attach --dry-run --group "${group}" --pid 2147483647
  [ ! -e "/sys/fs/cgroup/alpenglow/${group}" ] || fail 'dry-run created a cgroup'

  expect_kernelctl_error() {
    expected="$1"
    shift
    status=0
    "${kernelctl}" "$@" 2>"${tmp}/err" || status=$?
    if [ "${status}" -ne 1 ] || ! grep -Fxq "alpenglow-kernelctl: ${expected}" "${tmp}/err"; then
      fail "kernelctl $*: expected ${expected}, got status ${status}: $(cat "${tmp}/err")"
    fi
  }
  reject_policy() {
    printf '%s\n' "$2" > "${tmp}/invalid.json"
    expect_kernelctl_error "$1" apply --dry-run --policy "${tmp}/invalid.json" --runtime-state "${tmp}/state.env"
  }
  reject_policy InvalidCgroupPath '{"profile":"ci","groups":[{"path":"alpenglow/ok"},{"path":"alpenglow/../bad"}]}'
  reject_policy InvalidCgroupPath '{"profile":"ci","groups":[{"path":"alpenglow/."}]}'
  reject_policy MissingField '{"profile":"ci","groups":[{}]}'
  reject_policy UnexpectedToken '{"profile":"ci","groups":[{"path":null}]}'
  reject_policy UnexpectedToken '{"profile":"ci","groups":{}}'
  for field in memory_high memory_max; do
    reject_policy ValueTooLong "$(printf '{"profile":"ci","groups":[{"path":"alpenglow/ok","%s":"%04096d"}]}' "${field}" 0)"
  done
  reject_policy InvalidSysctl '{"profile":"ci","sysctl":{"kernel..invalid":"1"}}'
  reject_policy PathTooLong "$(printf '{"profile":"ci","sysctl":{"%0247d":"1"}}' 0)"
  printf 'keep\n' | cmp -s - "${tmp}/state.env" || fail 'dry-run modified runtime state'
  expect_kernelctl_error InvalidCgroupPath --dry-run attach --group . --pid 2147483647
  expect_kernelctl_error InvalidCgroupPath --dry-run attach --group 'bad/group' --pid 2147483647
  expect_kernelctl_error InvalidPid attach --dry-run --group "${group}" --pid 0
  expect_kernelctl_error MissingArgument --dry-run --policy
  expect_kernelctl_error MissingArgument --dry-run --runtime-state
  expect_kernelctl_error MissingArgument attach --dry-run --pid 2147483647 --group
  expect_kernelctl_error MissingArgument attach --dry-run --group "${group}" --pid
fi

echo "ci-zig: checking native and 32-bit init syscall words..."
zig test "${REPO_ROOT}/system/init/init.zig"
zig build-exe "${REPO_ROOT}/system/init/init.zig" -target arm-linux-musleabi -O ReleaseSmall -fno-emit-bin

printf 'ci-zig: ok\n'
