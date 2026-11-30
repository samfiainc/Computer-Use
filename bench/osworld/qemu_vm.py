#!/usr/bin/env python3
"""Run the official OSWorld ARM Ubuntu image under QEMU + HVF on Apple Silicon.

OSWorld documents VMware Fusion for Apple Silicon. Fusion needs a Broadcom login to download,
so this module boots the same disk (converted from VMDK to qcow2) under QEMU instead and exposes
it through OSWorld's provider interface (`desktop_env.providers.base.Provider`).

Layout under ``bench/osworld/vm`` (all gitignored):

    base.qcow2            the converted official disk, never written to
    run/overlay.qcow2     copy-on-write overlay; holds the internal snapshot ``init_state``
    run/vars.qcow2        UEFI variable store (qcow2 so `savevm` can snapshot it)
    run/qmp.sock          QMP control socket
    run/qemu.pid, run/serial.log, run/qemu.log (QEMU's own stderr)

Everything binds to 127.0.0.1. Guest ports are forwarded to host ports chosen away from the
OSWorld defaults because macOS itself listens on 5000 (AirPlay receiver):

    guest 5000 (control server)   -> host 15000
    guest 9222 (Chrome DevTools)  -> host 19222
    guest 8080 (VLC HTTP)         -> host 18080
    QEMU VNC display              -> host 15900  (debugging only; OSWorld's "vnc port")

CLI:  qemu_vm.py {start,stop,status,prepare,revert,save} [--fresh]
"""
from __future__ import annotations

import argparse
import json
import os
import shutil
import signal
import socket
import subprocess
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path

HERE = Path(__file__).resolve().parent
VM_DIR = Path(os.environ.get("CU_OSWORLD_VM_DIR", HERE / "vm"))
BASE = VM_DIR / "base.qcow2"
RUN = VM_DIR / "run"
OVERLAY = RUN / "overlay.qcow2"
VARS = RUN / "vars.qcow2"
QMP = RUN / "qmp.sock"
PIDFILE = RUN / "qemu.pid"
SERIAL = RUN / "serial.log"
QEMU_LOG = RUN / "qemu.log"

QEMU = shutil.which("qemu-system-aarch64") or "/opt/homebrew/bin/qemu-system-aarch64"
QEMU_IMG = shutil.which("qemu-img") or "/opt/homebrew/bin/qemu-img"
FIRMWARE_DIRS = [Path("/opt/homebrew/share/qemu"), Path("/usr/local/share/qemu"), Path("/usr/share/qemu")]

SERVER_PORT = int(os.environ.get("CU_OSWORLD_SERVER_PORT", 15000))
CHROMIUM_PORT = int(os.environ.get("CU_OSWORLD_CHROMIUM_PORT", 19222))
VLC_PORT = int(os.environ.get("CU_OSWORLD_VLC_PORT", 18080))
VNC_PORT = int(os.environ.get("CU_OSWORLD_VNC_PORT", 15900))
SNAPSHOT = "init_state"
SCREEN = (1920, 1080)
MEMORY_MB = int(os.environ.get("CU_OSWORLD_MEMORY_MB", 4096))
CPUS = int(os.environ.get("CU_OSWORLD_CPUS", 4))
GUEST_PASSWORD = "password"  # the published image's account is user / password


def server_url() -> str:
    return f"http://127.0.0.1:{SERVER_PORT}"


def _firmware(name: str) -> Path:
    for d in FIRMWARE_DIRS:
        if (d / name).exists():
            return d / name
    raise FileNotFoundError(f"{name} not found; is QEMU installed (brew install qemu)?")


def pid() -> int | None:
    try:
        p = int(PIDFILE.read_text().strip())
        os.kill(p, 0)
        return p
    except (FileNotFoundError, ValueError, ProcessLookupError, PermissionError):
        return None


def qmp(command: str, arguments: dict | None = None, timeout: float = 600.0) -> dict:
    """Run one QMP command and return its reply."""
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
        s.settimeout(timeout)
        s.connect(str(QMP))
        f = s.makefile("rw")
        json.loads(f.readline())  # greeting
        f.write(json.dumps({"execute": "qmp_capabilities"}) + "\n")
        f.flush()
        json.loads(f.readline())
        msg: dict = {"execute": command}
        if arguments:
            msg["arguments"] = arguments
        f.write(json.dumps(msg) + "\n")
        f.flush()
        while True:
            line = f.readline()
            if not line:
                raise RuntimeError("QMP connection closed")
            reply = json.loads(line)
            if "return" in reply or "error" in reply:
                return reply


def hmp(line: str, timeout: float = 600.0) -> str:
    reply = qmp("human-monitor-command", {"command-line": line}, timeout)
    if "error" in reply:
        raise RuntimeError(f"{line}: {reply['error']}")
    return reply.get("return", "")


def guest(path: str, payload: dict | None = None, timeout: float = 30.0) -> bytes:
    """One request to the guest control server (GET, or POST with a JSON body)."""
    data = json.dumps(payload).encode() if payload is not None else None
    req = urllib.request.Request(server_url() + path, data=data,
                                 headers={"Content-Type": "application/json"} if data else {})
    with urllib.request.urlopen(req, timeout=timeout) as r:
        return r.read()


def guest_sh(script: str, timeout: float = 120.0) -> dict:
    return json.loads(guest("/execute", {"command": ["bash", "-c", script], "shell": False}, timeout))


def server_ready(timeout: float = 5.0) -> bool:
    try:
        return guest("/screenshot", timeout=timeout)[:4] == b"\x89PNG"
    except (urllib.error.URLError, OSError, TimeoutError):
        return False


def wait_ready(timeout: float = 600.0) -> float:
    t0 = time.time()
    while time.time() - t0 < timeout:
        if pid() is None:
            raise RuntimeError(f"QEMU exited; see {SERIAL}")
        if server_ready():
            return time.time() - t0
        time.sleep(1.0)
    raise TimeoutError(f"guest control server did not answer within {timeout:.0f}s")


def _has_snapshot() -> bool:
    if not OVERLAY.exists():
        return False
    out = subprocess.run([QEMU_IMG, "snapshot", "-l", "-U", str(OVERLAY)], capture_output=True, text=True).stdout
    return any(SNAPSHOT in line.split() for line in out.splitlines())


def _create_disks(fresh: bool) -> None:
    if not BASE.exists():
        raise FileNotFoundError(f"{BASE} is missing; see README.md (download and convert the ARM image)")
    RUN.mkdir(parents=True, exist_ok=True)
    if fresh:
        for p in (OVERLAY, VARS):
            p.unlink(missing_ok=True)
    if not OVERLAY.exists():
        subprocess.run([QEMU_IMG, "create", "-q", "-f", "qcow2", "-b", str(BASE), "-F", "qcow2", str(OVERLAY)],
                       check=True)
    if not VARS.exists():
        subprocess.run([QEMU_IMG, "convert", "-f", "raw", "-O", "qcow2", str(_firmware("edk2-arm-vars.fd")),
                        str(VARS)], check=True)


def qemu_args(loadvm: bool) -> list[str]:
    fwd = ",".join([
        f"hostfwd=tcp:127.0.0.1:{SERVER_PORT}-:5000",
        f"hostfwd=tcp:127.0.0.1:{CHROMIUM_PORT}-:9222",
        f"hostfwd=tcp:127.0.0.1:{VLC_PORT}-:8080",
    ])
    args = [
        QEMU,
        "-name", "cu-osworld",
        "-machine", "virt,accel=hvf,highmem=on",
        "-cpu", "host",
        "-smp", str(CPUS),
        "-m", str(MEMORY_MB),
        "-drive", f"if=pflash,format=raw,readonly=on,file={_firmware('edk2-aarch64-code.fd')}",
        "-drive", f"if=pflash,format=qcow2,file={VARS}",
        # The image was installed on an NVMe disk with an e1000e NIC under VMware; keep both.
        "-drive", f"if=none,id=disk0,format=qcow2,file={OVERLAY},cache=unsafe,discard=unmap",
        "-device", "nvme,drive=disk0,serial=cuosworld0",
        "-netdev", f"user,id=net0,ipv6=off,{fwd}",
        "-device", "e1000e,netdev=net0,mac=52:54:00:c0:5e:01",
        "-device", f"virtio-gpu-pci,xres={SCREEN[0]},yres={SCREEN[1]}",
        "-device", "qemu-xhci",
        "-device", "usb-kbd",
        "-device", "usb-tablet",
        "-audiodev", "none,id=snd0",
        "-device", "intel-hda",
        "-device", "hda-duplex,audiodev=snd0",
        "-rtc", "base=utc,clock=host",
        "-display", "none",
        "-vnc", f"127.0.0.1:{VNC_PORT - 5900}",
        "-serial", f"file:{SERIAL}",
        "-qmp", f"unix:{QMP},server=on,wait=off",
        "-pidfile", str(PIDFILE),
    ]
    if loadvm:
        args += ["-loadvm", SNAPSHOT]
    return args


def sync_clock() -> None:
    """A restored snapshot wakes up at the time it was saved; set the guest clock from the host."""
    now = time.time()
    guest_sh(f"echo {GUEST_PASSWORD} | sudo -S date -u -s @{now:.0f} >/dev/null 2>&1; date -u +%s", timeout=30)


def start(fresh: bool = False, use_snapshot: bool = True) -> float:
    """Start QEMU if it is not running. Returns seconds until the control server answered."""
    if pid() is not None:
        return wait_ready()
    _create_disks(fresh)
    for p in (QMP, PIDFILE):
        p.unlink(missing_ok=True)
    loadvm = use_snapshot and _has_snapshot()
    t0 = time.time()
    with open(QEMU_LOG, "ab") as log:
        subprocess.Popen(qemu_args(loadvm), stdin=subprocess.DEVNULL, stdout=log, stderr=log,
                         start_new_session=True)
    for _ in range(100):
        if pid() is not None and QMP.exists():
            break
        time.sleep(0.1)
    wait_ready()
    if loadvm:
        sync_clock()
    return time.time() - t0


def stop() -> None:
    p = pid()
    if p is None:
        return
    try:
        qmp("quit", timeout=10)
    except Exception:
        os.kill(p, signal.SIGTERM)
    for _ in range(100):
        if pid() is None:
            break
        time.sleep(0.1)
    else:
        os.kill(p, signal.SIGKILL)
    for f in (QMP, PIDFILE):
        f.unlink(missing_ok=True)


def save(name: str = SNAPSHOT) -> float:
    t0 = time.time()
    out = hmp(f"savevm {name}")
    if out.strip():
        raise RuntimeError(f"savevm: {out.strip()}")
    return time.time() - t0


def revert(name: str = SNAPSHOT) -> float:
    """Restore the snapshot. Returns seconds until the control server answers again.

    QEMU 11.1 aborts on `loadvm` into a running aarch64/HVF machine (assertion in
    `vmstate_load_next`), so the revert is: quit QEMU, start it again with `-loadvm`. That takes
    7-12 s on an M5 Pro, restores RAM, devices and disk, and is what OSWorld's VMware provider
    does in effect (revertToSnapshot, then start).
    """
    t0 = time.time()
    stop()
    if name != SNAPSHOT:
        raise ValueError(f"only the {SNAPSHOT!r} snapshot is managed here")
    start()
    return time.time() - t0


# What `prepare` changes in the guest before the snapshot is taken. Nothing here touches the
# benchmark's applications or files; it only makes the image behave under QEMU as it does under
# the reference hypervisors, and keeps the guest away from the host's loopback services.
PREPARE = r"""
set -u
export DISPLAY=:0 XAUTHORITY=${XAUTHORITY:-/run/user/1000/gdm/Xauthority}
sudo_() { echo password | sudo -S "$@" 2>/dev/null; }
# 1. The benchmark's 1920x1080 screen (virtio-gpu comes up at its preferred mode; make it explicit).
out=$(xrandr | awk '/ connected/{print $1; exit}')
xrandr --output "$out" --mode 1920x1080 2>&1 || {
  xrandr --newmode 1920x1080_60 173.00 1920 2048 2248 2576 1080 1083 1088 1120 -hsync +vsync 2>&1
  xrandr --addmode "$out" 1920x1080_60 2>&1; xrandr --output "$out" --mode 1920x1080_60 2>&1; }
# 2. No screen blanking or lock while a task runs.
gsettings set org.gnome.desktop.session idle-delay 0
gsettings set org.gnome.desktop.screensaver lock-enabled false
xset s off -dpms 2>/dev/null
# 3. QEMU user networking exposes the host's loopback as 10.0.2.2. Refuse new connections to it;
#    replies to the forwarded control-server connections (which arrive from 10.0.2.2) still flow,
#    and DNS at 10.0.2.3 is untouched.
rule="-d 10.0.2.2 -m conntrack --ctstate NEW -j REJECT"
sudo_ iptables -C OUTPUT $rule 2>/dev/null || sudo_ iptables -I OUTPUT $rule
xrandr | head -3
"""


# Apple's M4/M5 cores have SME, and the guest kernel advertises it to user space, but SME
# instructions executed in an HVF guest raise SIGILL: Chromium's renderer dies ("Aw, Snap!
# Error code: 4") on pages that reach its SME code paths. QEMU's `host` CPU has no switch for
# it under HVF, so the guest kernel is told not to expose it. This only changes the kernel
# command line; VMware Fusion and x86 hosts never show the guest SME in the first place.
HIDE_SME = r"""
set -e
grep -q arm64.nosme /etc/default/grub || echo password | sudo -S sed -i \
  's/^GRUB_CMDLINE_LINUX_DEFAULT="\(.*\)"/GRUB_CMDLINE_LINUX_DEFAULT="\1 arm64.nosme"/' /etc/default/grub
echo password | sudo -S update-grub 2>&1 | tail -1
grep CMDLINE_LINUX_DEFAULT /etc/default/grub
"""


def reboot_guest(timeout: float = 300.0) -> float:
    """Reboot the guest OS inside the running VM and wait for the control server to return."""
    t0 = time.time()
    try:
        guest_sh("(sleep 1; echo password | sudo -S systemctl reboot) >/dev/null 2>&1 &", timeout=20)
    except (urllib.error.URLError, OSError, TimeoutError):
        pass
    time.sleep(10)
    while server_ready(3) and time.time() - t0 < 60:
        time.sleep(1)
    wait_ready(timeout)
    return time.time() - t0


def prepare() -> dict:
    """First boot from the pristine disk, configure, and save the `init_state` snapshot."""
    stop()
    boot = start(fresh=True, use_snapshot=False)
    features = guest_sh("grep -m1 Features /proc/cpuinfo")["output"]
    sme = None
    if " sme" in features:
        sme = {"grub": guest_sh(HIDE_SME)["output"].strip(), "reboot_seconds": round(reboot_guest(), 1)}
        sme["still_advertised"] = " sme" in guest_sh("grep -m1 Features /proc/cpuinfo")["output"]
    time.sleep(75)  # let the desktop session and boot-time services go quiet before the snapshot
    result = guest_sh(PREPARE)
    time.sleep(10)
    sync_clock()
    took = save()
    return {"boot_seconds": round(boot, 1), "savevm_seconds": round(took, 1), "hide_sme": sme,
            "prepare_output": result}


# --- OSWorld provider interface -----------------------------------------------------------------

try:  # available when OSWorld is on sys.path; the CLI works without it
    from desktop_env.providers.base import Provider, VMManager
except Exception:  # pragma: no cover
    Provider = object  # type: ignore
    VMManager = object  # type: ignore


class QemuVMManager(VMManager):  # type: ignore[misc]
    """One fixed local VM; nothing to register or allocate."""

    def initialize_registry(self, **kwargs): pass
    def add_vm(self, vm_path, **kwargs): pass
    def delete_vm(self, vm_path, **kwargs): pass
    def occupy_vm(self, vm_path, pid, **kwargs): pass
    def list_free_vms(self, **kwargs): return [str(OVERLAY)]
    def check_and_clean(self, **kwargs): pass
    def get_vm_path(self, **kwargs): return str(OVERLAY)


class QemuProvider(Provider):  # type: ignore[misc]
    """OSWorld provider for the QEMU/HVF guest; `revert_to_snapshot` restarts QEMU with `-loadvm`."""

    def __init__(self, region: str | None = None):
        self.region = region

    def start_emulator(self, path_to_vm: str, headless: bool = True, os_type: str = "Ubuntu"):
        start()

    def get_ip_address(self, path_to_vm: str) -> str:
        return f"127.0.0.1:{SERVER_PORT}:{CHROMIUM_PORT}:{VNC_PORT}:{VLC_PORT}"

    def save_state(self, path_to_vm: str, snapshot_name: str):
        save(snapshot_name)

    def revert_to_snapshot(self, path_to_vm: str, snapshot_name: str) -> str:
        revert(snapshot_name)
        return path_to_vm

    def stop_emulator(self, path_to_vm: str, region=None, *args, **kwargs):
        stop()


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("command", choices=["start", "stop", "status", "prepare", "revert", "save"])
    ap.add_argument("--fresh", action="store_true", help="start: discard the overlay and boot the pristine disk")
    a = ap.parse_args()
    if a.command == "start":
        print(json.dumps({"ready_seconds": round(start(fresh=a.fresh), 1), "server": server_url()}))
    elif a.command == "stop":
        stop()
    elif a.command == "status":
        print(json.dumps({"pid": pid(), "server_ready": pid() is not None and server_ready(),
                          "snapshot": _has_snapshot(), "server": server_url()}))
    elif a.command == "prepare":
        print(json.dumps(prepare(), indent=2))
    elif a.command == "revert":
        print(json.dumps({"revert_seconds": round(revert(), 2)}))
    elif a.command == "save":
        print(json.dumps({"savevm_seconds": round(save(), 2)}))


if __name__ == "__main__":
    sys.exit(main())
