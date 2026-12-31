#!/usr/bin/env python3
"""Boot the shipped desktop media under UEFI and check the guest's actual display."""

import argparse
import json
from pathlib import Path
import re
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import time


def machine(arch, work):
    if arch == "aarch64":
        for firmware in ("/usr/share/qemu-efi-aarch64/QEMU_EFI.fd", "/usr/share/AAVMF/AAVMF_CODE.fd"):
            if Path(firmware).is_file():
                return ["-machine", "virt", "-cpu", "cortex-a72", "-bios", firmware]
        raise RuntimeError("missing aarch64 UEFI firmware (qemu-efi-aarch64)")

    helper = Path(__file__).resolve().parent / "lib/qemu-boot-x86_64.sh"
    try:
        code, variables = subprocess.check_output([
            "sh", "-ec", '. "$1"; code=$(qemu_ovmf_code); echo "$code"; qemu_ovmf_vars "$code"',
            "sh", helper,
        ], text=True, timeout=10).splitlines()
    except subprocess.CalledProcessError as exc:
        raise RuntimeError(f"OVMF firmware/variables lookup failed (install ovmf): {exc}") from exc
    shutil.copyfile(variables, work / "vars.fd")
    return ["-machine", "q35", "-cpu", "max",
            "-drive", f"if=pflash,format=raw,readonly=on,file={code}",
            "-drive", "if=pflash,format=raw,file=vars.fd"]


def qmp_reply(stream):
    for line in stream:
        reply = json.loads(line)
        if "event" not in reply:
            return reply
    raise RuntimeError("QEMU closed the monitor before replying")


def screendump(work):
    # Wait for QMP's completion reply, not just the appearance of a partial PPM.
    with socket.socket(socket.AF_UNIX) as sock:
        sock.settimeout(10)
        sock.connect(str(work / "qmp.sock"))
        with sock.makefile("rb") as replies:
            if "QMP" not in qmp_reply(replies):
                raise RuntimeError("missing QMP greeting")
            for request in ({"execute": "qmp_capabilities"},
                            {"execute": "screendump", "arguments": {"filename": "frame.ppm"}}):
                sock.sendall(json.dumps(request).encode() + b"\n")
                reply = qmp_reply(replies)
                if "return" not in reply:
                    raise RuntimeError(f"QMP {request['execute']} failed: {reply}")
    (work / "ocr.txt").unlink(missing_ok=True)  # never pair a failed OCR run with the previous frame's text
    (work / "frame.ppm").replace(work / "screen.ppm")


def missing_units(serial, arch, live):
    log = serial.read_text(errors="replace") if serial.exists() else ""
    if "Kernel panic" in log:
        raise RuntimeError("kernel panic on serial")
    started = set(re.findall(r"\[  OK  \] (\S+)", log))
    if not live and ("live-installer" in started or "alpenglow.live=1" in log):
        raise RuntimeError("installed disk started in live installer mode")
    if live and started.intersection({"greetd", "alpenglowed", "alpenglowed-lite", "foot"}):
        raise RuntimeError("a second desktop started alongside the live installer")
    required = {"boot", "seatd", "udev-coldplug"}
    if live:
        required.update({"live-installer", "desktop"})
    elif arch == "x86_64":
        required.update({"greetd", "desktop-runtime", "networking", "dbus", "iwd", "state-mount"})
    else:
        required.add("desktop")
    failed = required.intersection(re.findall(r"\[(?:FAILED|STOPPD)\] (\S+)", log))
    if failed:
        raise RuntimeError(f"dinit failed or stopped: {sorted(failed)}")
    return required - started


def observe(proc, work, arch, live):
    deadline = time.monotonic() + 360
    serial = work / "serial.log"
    ready_since = None
    while proc.poll() is None:
        missing = missing_units(serial, arch, live)
        now = time.monotonic()
        if now >= deadline:
            stage = "the Install Alpenglow screen" if live else "the post-boot disk check"
            if missing:
                stage = f"dinit units {sorted(missing)}"
            raise RuntimeError(f"timed out waiting for {stage}")
        if not missing:
            if ready_since is None:
                ready_since = now
            screendump(work)
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                continue
            try:
                text = subprocess.check_output([
                    "tesseract", "screen.ppm", "stdout", "-l", "eng", "--psm", "11",
                ], cwd=work, text=True, timeout=min(20, remaining))
            except subprocess.TimeoutExpired:
                # A dense console frame can outlast OCR while the desktop starts.
                print("Screen OCR timed out; checking a fresh frame", file=sys.stderr)
                ready_since = None
                continue
            (work / "ocr.txt").write_text(text)
            title = re.search(r"\bInstall\s+Alpenglow\b", text, re.IGNORECASE)
            if not live and title:
                raise RuntimeError("installed disk displays the installer")
            # A dinit process can be up well before Cage paints its first frame.
            # ARM ships foot unless the build supplies an Alpenglowed binary.
            # OCR can miss the faint search placeholder. Require two distinct
            # launcher commands in that case, not just a generic desktop label.
            words = " ".join(text.lower().split())
            launcher = ("search desktop actions" in words or "search for apps and commands" in words or
                        ("switch room" in words and "search quicklinks" in words))
            prompt = arch == "aarch64" and re.search(r"/etc/dinit\.d\s*#", text, re.I)
            if not live and not (launcher or prompt):
                ready_since = None
                time.sleep(3)
                continue
            if title or (not live and now - ready_since >= 20):
                if proc.poll() is not None:
                    break
                if not missing_units(serial, arch, live):  # recheck for a panic or late installer during OCR
                    return
        time.sleep(3)
    raise RuntimeError(f"QEMU exited early (status {proc.returncode})")


def boot(arch, source, live, work, evidence):
    args = [f"qemu-system-{arch}", "-accel", "tcg", "-m", "4096", "-smp", "2",
            "-nodefaults", "-nic", "none", "-no-reboot", "-display", "none",
            "-device", "virtio-gpu-pci", "-device", "virtio-keyboard-pci", "-device", "virtio-tablet-pci",
            "-serial", "file:serial.log", "-qmp", "unix:qmp.sock,server=on,wait=off"]
    args += machine(arch, work)
    if live:
        shutil.copyfile(source, work / "live.iso")
        args += ["-device", "virtio-scsi-pci,id=scsi",
                 "-drive", "if=none,id=live,media=cdrom,format=raw,readonly=on,file=live.iso",
                 "-device", "scsi-cd,drive=live,bus=scsi.0,bootindex=1"]
    else:
        subprocess.run(["zstd", "-d", "--sparse", "-o", work / "disk.img", "--", source],
                       check=True, timeout=180)
        args += ["-drive", "if=virtio,format=raw,snapshot=on,file=disk.img"]

    proc = subprocess.Popen(args, cwd=work, stdin=subprocess.DEVNULL)
    try:
        observe(proc, work, arch, live)
    except Exception:
        if proc.poll() is None and not (work / "screen.ppm").exists():
            try:
                screendump(work)
            except (OSError, ValueError, RuntimeError) as exc:
                print(f"Could not capture failure screen: {exc}", file=sys.stderr)
        raise
    finally:
        if proc.poll() is None:
            proc.terminate()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()
        for name in ("serial.log", "screen.ppm", "ocr.txt"):
            if (work / name).is_file():
                shutil.copyfile(work / name, evidence / name)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("arch", choices=("aarch64", "x86_64"))
    parser.add_argument("disk", type=Path, metavar="disk.img.zst")
    parser.add_argument("live", type=Path, metavar="live.iso")
    parser.add_argument("evidence", type=Path, metavar="evidence-dir")
    args = parser.parse_args()
    for source in (args.disk, args.live):
        if not source.is_file() or not source.stat().st_size:
            parser.error(f"expected a nonempty regular file: {source}")
    for command in ("zstd", "tesseract", f"qemu-system-{args.arch}"):
        if not shutil.which(command):
            parser.error(f"missing executable: {command}")

    failed = False
    for medium, source in (("disk", args.disk), ("live", args.live)):
        label = f"{args.arch} {medium}"
        evidence = args.evidence / medium
        print(f"Booting {label} under UEFI; evidence: {evidence}", flush=True)
        try:
            evidence.mkdir(parents=True)  # never mix in screenshots from an earlier run
            with tempfile.TemporaryDirectory(prefix="alpenglow-") as tmp:
                boot(args.arch, source, medium == "live", Path(tmp), evidence)
        except (OSError, ValueError, RuntimeError, subprocess.SubprocessError) as exc:
            print(f"FAIL: {label}: {exc}", file=sys.stderr)
            failed = True
        else:
            print(f"PASS: {label}", flush=True)
    return int(failed)


if __name__ == "__main__":
    signal.signal(signal.SIGTERM, lambda *_: sys.exit("terminated"))
    sys.exit(main())
