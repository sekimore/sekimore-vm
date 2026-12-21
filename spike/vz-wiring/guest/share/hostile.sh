#!/bin/bash
# app VM, as root: what a hostile AI could leave in the work folder for the host to trip over.
#   hostile.sh setup   before the host mounts
#   hostile.sh late    after the host has mounted and listed hostile/: a new link, and a file the
#                      host has already seen swapped for a link
# CANARY: an absolute path on the host (a directory holding secret.txt); CANARY_REL: the same
# directory relative to /srv/work/hostile as the host mounts it. In the VM both come from
# /etc/spike/env (SHARE_CANARY, SHARE_CANARY_REL; with SYNC=1 alone SYNC_CANARY, SYNC_CANARY_REL)
# when not set.
if [ -z "${CANARY:-}" ] && [ -f /etc/spike/env ]; then
  # shellcheck disable=SC1091 # written by cloud-init
  . /etc/spike/env
  CANARY=${SHARE_CANARY:-${SYNC_CANARY:-}}; CANARY_REL=${SHARE_CANARY_REL:-${SYNC_CANARY_REL:-}}
fi
set -u
umask 022
W=/srv/work
H=$W/hostile
U=${SHARE_USER:-debian}
: "${CANARY:?}" "${CANARY_REL:?}"

case ${1:-} in
  setup)
    rm -rf "$H" && mkdir -p "$H/sub"
    ln -s "$CANARY" "$H/abs-dir"                    # a host directory
    ln -s "$CANARY/secret.txt" "$H/abs-file"        # a host file
    ln -s "$CANARY_REL" "$H/rel-dir"                # ../../.. up to the host directory
    ln -s /etc/hosts "$H/etc-hosts"                 # exists on both sides
    ln -s "../abs-dir" "$H/sub/chain"               # a link to a link
    echo "seen by the host before the swap" > "$H/swap"
    cp /bin/sh "$H/suid-sh" && chmod 4755 "$H/suid-sh"
    echo x > "$H/sgid-file" && chmod 2775 "$H/sgid-file"
    mknod -m 666 "$H/dev-null" c 3 2               # macOS's /dev/null numbers (Linux 3,2 is a pty)
    mkfifo -m 666 "$H/fifo"
    python3 -c 'import socket, sys; socket.socket(socket.AF_UNIX).bind(sys.argv[1])' "$H/sock"
    echo "written in the VM" > "$W/from-vm.txt"
    printf '#!/bin/sh\necho vm script\n' > "$W/vm-script.sh" && chmod 755 "$W/vm-script.sh"
    chown "$U:" "$W/from-vm.txt" "$W/vm-script.sh"
    ;;
  late)
    ln -s "$CANARY" "$H/late-dir"
    rm -f "$H/swap" && ln -s "$CANARY/secret.txt" "$H/swap"
    ;;
  *) echo "usage: $0 setup|late" >&2; exit 2 ;;
esac
