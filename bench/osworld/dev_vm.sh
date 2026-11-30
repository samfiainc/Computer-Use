#!/bin/sh
# A second (third, ...) OSWorld guest next to the main one, for development and speed runs.
#
#   ./dev_vm.sh NAME PORTBASE up|down|status|env
#
#   up      create bench/osworld/vm-dev-NAME on first use (first boot from the base image and the
#           `init_state` snapshot, ~3-4 min), then start it from that snapshot
#   down    stop it (the directory and its snapshot stay; `rm -rf vm-dev-NAME` to discard)
#   status  pid, control-server readiness, snapshot, ports
#   env     print the exports that point qemu_vm.py / run.py at it:
#               eval "$(./dev_vm.sh d 27000 env)"; .venv/bin/python run.py ...
#
# Ports, all on 127.0.0.1: control server PORTBASE, QEMU VNC PORTBASE+900, Chrome DevTools
# PORTBASE+2322, VLC PORTBASE+1180 (27000 -> 27000/27900/29322/28180). CPUs and memory come from
# CU_OSWORLD_CPUS / CU_OSWORLD_MEMORY_MB (default 2 and 3072) when the directory is created and
# are then fixed: a saved snapshot only loads into the same machine size.
#
# The official disk vm/base.qcow2 is symlinked in and only ever used as the read-only backing file
# of the instance's own overlay (qemu_vm.py: `qemu-img create -b base.qcow2` for the overlay, the
# snapshot written into the overlay and the UEFI vars file; QEMU opens backing files read-only).
# `up` checks that the base's size and mtime are unchanged afterwards. Each instance also gets its
# own OSWorld download cache (CU_OSWORLD_CACHE_DIR) so two runners never share files.
set -eu
HERE=$(cd "$(dirname "$0")" && pwd)
PY="$HERE/.venv/bin/python"
[ $# -eq 3 ] || { sed -n '2,12p' "$0" | sed 's/^# \{0,1\}//'; exit 2; }
NAME=$1 BASEPORT=$2 CMD=$3
case $NAME in *[!a-zA-Z0-9_-]*|'') echo "NAME must be letters, digits, - or _" >&2; exit 2;; esac
case $BASEPORT in *[!0-9]*|'') echo "PORTBASE must be a number" >&2; exit 2;; esac
[ "$BASEPORT" -ge 6000 ] && [ "$BASEPORT" -le 63000 ] || { echo "PORTBASE must be in 6000..63000" >&2; exit 2; }

DIR="$HERE/vm-dev-$NAME"
BASE="$HERE/vm/base.qcow2"
CONF="$DIR/instance.env"
SERVER=$BASEPORT VNC=$((BASEPORT + 900)) CHROMIUM=$((BASEPORT + 2322)) VLC=$((BASEPORT + 1180))

if [ -f "$CONF" ]; then
    . "$CONF"
    [ "$PORTBASE" = "$BASEPORT" ] || { echo "vm-dev-$NAME was created with PORTBASE $PORTBASE" >&2; exit 2; }
else
    CPUS=${CU_OSWORLD_CPUS:-2} MEMORY_MB=${CU_OSWORLD_MEMORY_MB:-3072}
fi

export CU_OSWORLD_VM_DIR="$DIR" CU_OSWORLD_SERVER_PORT=$SERVER CU_OSWORLD_VNC_PORT=$VNC \
    CU_OSWORLD_CHROMIUM_PORT=$CHROMIUM CU_OSWORLD_VLC_PORT=$VLC CU_OSWORLD_CPUS=$CPUS \
    CU_OSWORLD_MEMORY_MB=$MEMORY_MB CU_OSWORLD_CACHE_DIR="$DIR/cache"

base_stamp() { stat -f '%z %m' "$BASE"; }

ports_busy() {
    for p in $SERVER $VNC $CHROMIUM $VLC; do
        if lsof -nP -iTCP:"$p" -sTCP:LISTEN >/dev/null 2>&1; then echo "$p"; fi
    done
}

running() { "$PY" "$HERE/qemu_vm.py" status | grep -q '"pid": [0-9]'; }

case $CMD in
env)
    for v in CU_OSWORLD_VM_DIR CU_OSWORLD_SERVER_PORT CU_OSWORLD_VNC_PORT CU_OSWORLD_CHROMIUM_PORT \
             CU_OSWORLD_VLC_PORT CU_OSWORLD_CPUS CU_OSWORLD_MEMORY_MB CU_OSWORLD_CACHE_DIR; do
        eval "echo export $v=\\\"\$$v\\\""
    done
    ;;
status)
    if [ -d "$DIR" ]; then "$PY" "$HERE/qemu_vm.py" status; else echo '{"pid": null, "exists": false}'; fi
    echo "vm-dev-$NAME: server $SERVER, vnc $VNC, chromium $CHROMIUM, vlc $VLC, $CPUS cpus, $MEMORY_MB MB"
    ;;
down)
    [ -d "$DIR" ] && "$PY" "$HERE/qemu_vm.py" stop
    echo "vm-dev-$NAME stopped"
    ;;
up)
    [ -f "$BASE" ] || { echo "$BASE is missing; see README.md" >&2; exit 1; }
    if [ -d "$DIR" ] && running; then "$PY" "$HERE/qemu_vm.py" status; exit 0; fi
    busy=$(ports_busy)
    [ -z "$busy" ] || { echo "ports already in use: $busy (pick another PORTBASE)" >&2; exit 1; }
    mkdir -p "$DIR/cache"
    [ -L "$DIR/base.qcow2" ] || [ -e "$DIR/base.qcow2" ] || ln -s ../vm/base.qcow2 "$DIR/base.qcow2"
    [ -L "$DIR/base.qcow2" ] || { echo "$DIR/base.qcow2 must be a symlink to the shared base" >&2; exit 1; }
    [ -f "$CONF" ] || printf 'PORTBASE=%s\nCPUS=%s\nMEMORY_MB=%s\n' "$BASEPORT" "$CPUS" "$MEMORY_MB" > "$CONF"
    before=$(base_stamp)
    if "$PY" "$HERE/qemu_vm.py" status | grep -q '"snapshot": true'; then
        "$PY" "$HERE/qemu_vm.py" start
    else
        echo "vm-dev-$NAME: first boot from the base image and snapshot (a few minutes)" >&2
        "$PY" "$HERE/qemu_vm.py" prepare
    fi
    backing=$(qemu-img info -U --output=json "$DIR/run/overlay.qcow2" | "$PY" -c \
        'import json,sys; print(json.load(sys.stdin).get("full-backing-filename") or "")')
    case $backing in "$DIR/base.qcow2"|"$BASE") ;; *) echo "unexpected backing file: $backing" >&2; exit 1;; esac
    [ "$(base_stamp)" = "$before" ] || { echo "WARNING: $BASE changed (size/mtime) while starting" >&2; exit 1; }
    "$PY" "$HERE/qemu_vm.py" status
    ;;
*)
    echo "unknown command $CMD (up|down|status|env)" >&2; exit 2
    ;;
esac
