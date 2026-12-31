"""Print milliseconds from QEMU launch to the first serial login prompt."""

import os
import select
import signal
import subprocess
import sys
import time


# Preserve the benchmark's timeout in tenths of a second, without polling.
polls = os.getenv("BENCH_MAX_POLLS", "600")
if not polls.isdecimal() or int(polls) == 0:
    sys.exit("bench: BENCH_MAX_POLLS must be a positive integer")

with open(sys.argv[1], "wb") as log:
    start = time.monotonic_ns()
    deadline = start + int(polls) * 100_000_000
    proc = subprocess.Popen(sys.argv[2:], stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                            stderr=subprocess.STDOUT)
    elapsed = None
    stopped = False
    tail = b""
    try:
        while True:
            remaining = (deadline - time.monotonic_ns()) / 1e9
            if remaining <= 0 or not select.select([proc.stdout], [], [], remaining)[0]:
                sys.exit("bench: timed out waiting for login marker")
            data = os.read(proc.stdout.fileno(), 16384)
            if not data:
                break
            # A prompt can span two reads and has no trailing newline.
            chunk = tail + data
            if b"login:" in chunk:
                elapsed = time.monotonic_ns() - start
            log.write(data)
            if elapsed is not None:
                break
            tail = chunk[-5:]
    finally:
        # QEMU may exit immediately after login. Preserve an error on exit,
        # and keep the time spent stopping a running guest out of the sample.
        try:
            proc.wait(timeout=0.05)
        except subprocess.TimeoutExpired:
            stopped = True
            proc.terminate()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()

if proc.returncode and not (stopped and proc.returncode == -signal.SIGTERM):
    sys.exit(f"bench: QEMU exited with an error (status {proc.returncode})")
if elapsed is None:
    sys.exit("bench: login marker not found")
print(elapsed // 1_000_000)
