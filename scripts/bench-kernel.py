#!/usr/bin/env python3
"""Compare timers and CPU limits using one x86 kernel and one RAM root, offline."""

import argparse
import json
import os
from pathlib import Path
import re
import runpy
import shutil
import statistics
import subprocess
import tempfile
import time


scripts = Path(__file__).resolve().parent
acceptance = runpy.run_path(str(scripts / "test-release-image-acceptance.py"))


def measure(args, work, flags, machine):
    serial = work / "serial.sock"
    serial.unlink(missing_ok=True)
    command = ["qemu-system-x86_64", "-machine", machine, "-accel", args.accel,
               "-cpu", "host" if args.accel == "kvm" else "max", "-smp", "4",
               "-m", "4096" if args.graphics else "1024", "-nic", "none", "-no-reboot",
               "-nodefaults", "-display", "none", "-monitor", "none",
               "-serial", "unix:serial.sock,server=on,wait=off",
               "-kernel", str(args.kernel.resolve()), "-initrd", "bench.cpio",
               "-append", "console=ttyS0,115200 alpenglow.live=1 init=/init quiet printk.time=1 " + flags]
    if args.graphics:
        command += ["-device", "virtio-gpu-pci", "-device", "virtio-keyboard-pci"]
    start = time.monotonic()
    proc = subprocess.Popen(command, cwd=work)
    console = None
    try:
        console = acceptance["Console"](proc, serial)
        console.expect(b"login:", "boot", reject=b"Kernel panic")
        login_ms = round((time.monotonic() - start) * 1000, 2)
        console.first_login()
        if args.graphics:
            console.command("for i in $(/bin/busybox seq 1 60); do test -S /run/user/770/wayland-0 "
                            "&& break; sleep 1; done; test -S /run/user/770/wayland-0", "Wayland")
        console.send("dmesg | grep -E 'smp: |Run /init|Unpacking initramfs|Freeing initrd|ata[0-9]+: SATA'; "
                     "cat /sys/devices/system/clocksource/clocksource0/available_clocksource; "
                     "grep '^MemAvailable:' /proc/meminfo; "
                     "/kernel-probe && echo PROBE-OK || echo PROBE-FAILED")
        result = console.expect(rb"\nPROBE-OK\r?\n", "kernel probe", reject=rb"\nPROBE-FAILED")
        record = json.loads(re.search(rb"kernel-bench (\{[^\r\n]+\})", result).group(1))
        record["available_kb"] = int(re.search(rb"MemAvailable:\s+(\d+) kB", result).group(1))
        if record["cpus"] != (2 if "maxcpus=2" in flags else 4):
            raise RuntimeError("guest CPU count does not match the requested control")
        expect_clock = args.accel == "kvm" and flags not in ("nopv", "no-kvmclock")
        if (b"kvm-clock" in result) != expect_clock:
            raise RuntimeError("unexpected KVM clock availability for " + (flags or "default"))
        if (b"ata1: SATA" in result) != (machine == "q35"):
            raise RuntimeError("unexpected SATA controller for " + machine)

        # These are guest intervals. Initramfs decompression and driver startup overlap.
        def stamp(marker):
            match = re.search(rb"\[\s*([0-9.]+)\] " + marker, result)
            if not match:
                raise RuntimeError(f"missing kernel timestamp: {marker!r}")
            return float(match.group(1)) * 1000

        record["secondary_cpus_ms"] = round(stamp(b"smp: Brought up") - stamp(b"smp: Bringing up"), 2)
        record["initrd_ms"] = round(stamp(b"Freeing initrd") - stamp(b"Unpacking initramfs"), 2)
        record["init_ms"] = round(stamp(b"Run /init"), 2)
        if args.graphics:
            # /proc reports process start in x86 USER_HZ (100 Hz), not the
            # kernel's scheduling frequency. This is not first-frame latency.
            console.send("/bin/busybox awk '$2 ~ /^\\((udevd|greetd|cage|foot|alpenglowed)\\)$/ "
                         "{ print $2, $22 }' /proc/[0-9]*/stat; echo STARTS-END")
            starts = console.expect(rb"\nSTARTS-END\r?\n", "desktop process times")
            for process, ticks in re.findall(rb"^\(([a-z]+)\) (\d+)\r?$", starts, re.M):
                record.setdefault(process.decode() + "_start_ms", int(ticks) * 10)
        return {"login_ms": login_ms, **record}
    finally:
        if console:
            console.close()
        acceptance["stop"](proc)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("kernel", type=Path)
    parser.add_argument("initrd", type=Path)
    parser.add_argument("--accel", choices=("kvm", "tcg"), default="tcg")
    parser.add_argument("--graphics", action="store_true", help="boot the Wayland session")
    args = parser.parse_args()
    controls = ["maxcpus=2 nohz=off highres=off", "maxcpus=2 nohz=off", "maxcpus=2", ""]
    if args.accel == "kvm":
        controls.extend(["nopv", "no-kvmclock"])
    # Only the diskless VM can omit the controller. ISO boots still need it.
    modes = [(flags, "q35") for flags in controls] + [("", "q35,sata=off")]
    results = {mode: [] for mode in modes}
    print(subprocess.check_output(["qemu-system-x86_64", "--version"], text=True).splitlines()[0], args.accel)
    print("Host CPUs:", os.cpu_count(), "load average:", os.getloadavg())
    with tempfile.TemporaryDirectory(dir="/tmp") as tmp:
        work = Path(tmp)
        subprocess.run(["zig", "cc", "-target", "x86_64-linux-musl", "-O2", "-static", "-s",
                        str(scripts / "bench-kernel.c"), "-o", "kernel-probe"], cwd=work, check=True)
        # Prefix a separate, padded newc archive. Neither shipping file is modified.
        with (work / "bench.cpio").open("wb") as output, args.initrd.open("rb") as source:
            subprocess.run(["cpio", "-o", "-H", "newc"], cwd=work, input=b"kernel-probe\n",
                           stdout=output, check=True)
            shutil.copyfileobj(source, output)
        for trial in range(5):
            for mode in modes:
                flags, machine = mode
                print(f"Booting {machine} {flags or 'default'}, trial {trial + 1}", flush=True)
                sample = measure(args, work, flags, machine)
                results[mode].append(sample)
                print(json.dumps({"trial": trial + 1, "mode": flags or "default", "machine": machine, **sample}), flush=True)
            modes = modes[1:] + modes[:1]

    for (flags, machine), samples in results.items():
        print(machine, flags or "default", "median [min, max]")
        for metric in sorted(set.intersection(*(set(s) for s in samples))):
            values = [s[metric] for s in samples]
            print(f"  {metric}: {statistics.median(values)} [{min(values)}, {max(values)}]")


if __name__ == "__main__":
    main()
