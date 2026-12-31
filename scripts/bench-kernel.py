#!/usr/bin/env python3
"""Compare x86 boot and runtime settings offline, optionally against a released pair."""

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


def host_ticks(pid):
    # Linux fields 14 and 15 include all QEMU threads, including guest execution.
    fields = Path(f"/proc/{pid}/stat").read_text().rsplit(") ", 1)[1].split()
    return int(fields[11]) + int(fields[12])


def measure(args, work, mode, machine):
    reference = mode == "reference"
    flags, _, probe = ("" if reference else mode).partition("/")
    disk = mode in ("candidate-disk", "reference-disk")
    serial = work / "serial.sock"
    serial.unlink(missing_ok=True)
    command = ["qemu-system-x86_64", "-machine", machine, "-accel", args.accel,
               "-cpu", "host" if args.accel == "kvm" else "max", "-smp", "4",
               "-m", "4096" if args.graphics else "1024", "-nic", "none", "-no-reboot",
               "-nodefaults", "-display", "none", "-monitor", "none",
               "-serial", "unix:serial.sock,server=on,wait=off"]
    if disk:
        # Boot through SeaBIOS and Limine. Each trial gets a fresh overlay.
        command += ["-drive", f"file={mode},format=raw,if=virtio,snapshot=on"]
        if not args.graphics:
            command += ["-device", "VGA"]
    else:
        kernel = args.reference[0] if reference else args.kernel
        command += ["-kernel", str(kernel.resolve()), "-initrd", "reference.cpio" if reference else "bench.cpio",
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
        if disk:
            console.command("grep -q ' /state bcachefs rw' /proc/mounts", "persistent disk boot")
            return {"login_ms": login_ms}
        if "initcall_debug" in flags.split():
            # Keep tracing out of timed boots. Select kernel events in the guest
            # so a large log cannot truncate the serial buffer or expose a login.
            console.send("dmesg | grep -E 'initcall .* after [0-9]{4,} usecs|initcall pci_subsys_init|"
                         "PCI: ECAM|APIC timer|calibrat|smp: |raid6: |Unpacking initramfs|Freeing initrd|Run /init'; "
                         "for dev in /sys/bus/pci/devices/*; do echo PCI ${dev##*/} $(cat $dev/vendor $dev/device); done; "
                         "echo TRACE-END")
            trace = console.expect(rb"\nTRACE-END\r?\n", "startup profile")
            for line in trace.splitlines():
                if re.match(rb"^\[\s*[0-9]+\.[0-9]+\] |^PCI 0000:", line):
                    print(line.decode(errors="replace"))
            return sorted(re.findall(rb"^PCI 0000:[^\r\n]+", trace, re.M))
        if args.graphics:
            console.command("for i in $(/bin/busybox seq 1 60); do test -S /run/user/770/wayland-0 "
                            "&& break; sleep 1; done; test -S /run/user/770/wayland-0", "Wayland")
        polling = "cpuidle_haltpoll.force=1" in flags.split()
        if polling:
            console.command("cd /sys/devices/system/cpu && grep -qx haltpoll cpuidle/current_driver "
                            "&& grep -qx haltpoll cpuidle/current_governor && grep -qx POLL cpu0/cpuidle/state0/name",
                            "guest halt polling active")
            counters = ("/bin/busybox awk '/^[0-9]+$/ {sum += $1} END {print \"POLL\", sum+0}' "
                        "cpu*/cpuidle/state0/")
            console.send(counters + "usage; " + counters + "time")
        console.send("dmesg | grep -E 'smp: |Run /init|Unpacking initramfs|Freeing initrd|ata[0-9]+: SATA|Dynamic Preempt:'; "
                     "clock=/sys/devices/system/clocksource/clocksource0; "
                     "cat $clock/available_clocksource; echo ACTIVE $(cat $clock/current_clocksource); "
                     "grep '^MemAvailable:' /proc/meminfo; "
                     f"/kernel-probe {probe} && echo PROBE-OK || echo PROBE-FAILED")
        result = console.expect(rb"\nIDLE-BEGIN\r?\n", "idle start", reject=rb"\nPROBE-FAILED")
        if args.accel == "kvm":
            before = host_ticks(proc.pid)
        result += console.expect(rb"\n?IDLE-END\r?\n", "idle end", reject=rb"\nPROBE-FAILED")
        if args.accel == "kvm":
            after = host_ticks(proc.pid)
        result += console.expect(rb"\n?LOAD-BEGIN\r?\n", "load start", reject=rb"\nPROBE-FAILED")
        if args.accel == "kvm":
            end = host_ticks(proc.pid)
        result += console.expect(rb"\nPROBE-OK\r?\n", "kernel probe", reject=rb"\nPROBE-FAILED")
        record = json.loads(re.search(rb"kernel-bench (\{[^\r\n]+\})", result).group(1))
        record["available_kb"] = int(re.search(rb"MemAvailable:\s+(\d+) kB", result).group(1))
        if (record["busy_slice_ns"] == 250000) != (probe == "short"):
            raise RuntimeError("foreground slice did not match the requested control")
        if not 0 <= record["busy_timerfd120hz_p95_us"] <= record["busy_reply120hz_p95_us"]:
            raise RuntimeError("reply preceded its timer deadline")
        if args.accel == "kvm":
            tick_ms = 1000 / os.sysconf("SC_CLK_TCK")
            record["host_idle_cpu_ms"] = (after - before) * tick_ms
            record["host_work_cpu_ms"] = (end - after) * tick_ms
            record["host_busy_cpu_ms"] = (host_ticks(proc.pid) - end) * tick_ms
        if polling:
            console.send(counters + "usage; " + counters + "time; echo POLL-END")
            result += console.expect(rb"\nPOLL-END\r?\n", "polling counters")
            entries, usec, final_entries, final_usec = map(int, re.findall(rb"^POLL (\d+)\r?$", result, re.M))
            if final_entries <= entries or final_usec <= usec:
                raise RuntimeError("guest polling counters did not advance")
            record["poll_entries"] = final_entries - entries
            record["poll_ms"] = (final_usec - usec) / 1000
        if not reference and record["cpus"] != (2 if "maxcpus=2" in flags.split() else 4):
            raise RuntimeError("guest CPU count does not match the requested control")
        # The guest can switch to a stable TSC after secondary CPU startup.
        expect_clock = args.accel == "kvm" and flags not in ("nopv", "no-kvmclock")
        record["kvm_clock_active"] = int(re.search(rb"^ACTIVE (\S+)", result, re.M).group(1) == b"kvm-clock")
        if not reference and (b"kvm-clock" in result) != expect_clock:
            raise RuntimeError("unexpected KVM clock availability for " + (flags or "default"))
        if (b"ata1: SATA" in result) != (machine == "q35"):
            raise RuntimeError("unexpected SATA controller for " + machine)
        if not reference:
            policy = b"full" if "preempt=full" in flags.split() else b"lazy"
            if b"Dynamic Preempt: " + policy not in result:
                raise RuntimeError("unexpected preemption policy for " + (flags or "default"))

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
    parser.add_argument("--reference", nargs=2, type=Path, metavar=("KERNEL", "INITRD"),
                        help="also boot a previous release with its own defaults")
    parser.add_argument("--disks", nargs=2, type=Path, metavar=("CANDIDATE", "REFERENCE"),
                        help="also time two fresh raw disks with a bcachefs state partition")
    parser.add_argument("--accel", choices=("kvm", "tcg"), default="tcg")
    parser.add_argument("--graphics", action="store_true", help="boot the Wayland session")
    args = parser.parse_args()
    controls = ["maxcpus=2 nohz=off highres=off", "maxcpus=2 nohz=off", "maxcpus=2", ""]
    if args.accel == "kvm":
        controls.extend(["nopv", "no-kvmclock", "cpuidle_haltpoll.force=1"])
    archives = {"bench.cpio": args.initrd}
    if args.reference:
        controls.append("reference")
        archives["reference.cpio"] = args.reference[1]
    # Only the diskless VM can omit the controller. ISO boots still need it.
    modes = [(flags, "q35") for flags in controls] + [("", "q35,sata=off"), ("pci=lastbus=0", "q35,sata=off")]
    if args.accel == "kvm":
        modes.extend((mode, "q35,sata=off") for mode in (
            "cpuidle_haltpoll.force=1", "preempt=full", "preempt=lazy/near", "preempt=lazy/short", "preempt=full/short"))
    if args.disks:
        modes.extend([("candidate-disk", "q35"), ("reference-disk", "q35")])
    results = {mode: [] for mode in modes}
    print(subprocess.check_output(["qemu-system-x86_64", "--version"], text=True).splitlines()[0], args.accel)
    print("Host CPUs:", os.cpu_count(), "load average:", os.getloadavg())
    with tempfile.TemporaryDirectory(dir="/tmp") as tmp:
        work = Path(tmp)
        if args.disks:
            (work / "candidate-disk").symlink_to(args.disks[0].resolve(strict=True))
            (work / "reference-disk").symlink_to(args.disks[1].resolve(strict=True))
        subprocess.run(["zig", "cc", "-target", "x86_64-linux-musl", "-O2", "-static", "-s",
                        str(scripts / "bench-kernel.c"), "-o", "kernel-probe"], cwd=work, check=True)
        # Prefix a separate, padded newc archive. Neither shipping file is modified.
        probe = subprocess.check_output(["cpio", "-o", "-H", "newc"], cwd=work, input=b"kernel-probe\n")
        for name, initrd in archives.items():
            with (work / name).open("wb") as output, initrd.open("rb") as source:
                output.write(probe)
                shutil.copyfileobj(source, output)
        for trial in range(5):
            for mode in modes:
                flags, machine = mode
                print(f"Booting {machine} {flags or 'default'}, trial {trial + 1}", flush=True)
                sample = measure(args, work, flags, machine)
                results[mode].append(sample)
                print(json.dumps({"trial": trial + 1, "mode": flags or "default", "machine": machine, **sample}), flush=True)
            modes = modes[1:] + modes[:1]
        profile = "initcall_debug log_buf_len=1M apic=verbose"
        print("Separate untimed boots: slow initcalls and PCI devices", flush=True)
        devices = measure(args, work, profile, "q35,sata=off")
        print("Without legacy peer bridge probes on this single-bus VM", flush=True)
        if not devices or devices != measure(args, work, profile + " pci=lastbus=0", "q35,sata=off"):
            raise RuntimeError("PCI enumeration differs between boot profiles")

    for (flags, machine), samples in results.items():
        print(machine, flags or "default", "median [min, max]")
        for metric in sorted(set.intersection(*(set(s) for s in samples))):
            values = [s[metric] for s in samples]
            print(f"  {metric}: {statistics.median(values)} [{min(values)}, {max(values)}]")


if __name__ == "__main__":
    main()
