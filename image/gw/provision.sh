#!/bin/bash
# The gw VM image, on top of the guest provisioning (spike/win-cable/guest/provision.sh: the
# forwarders and the control channel). Runs once as root in the provisioning boot, while the VM
# still has its NAT NIC:
#   1. builds sekimore-gw's .deb from the pinned source (third_party/sekimore-gw/pin.json) with
#      Debian's own cargo, with the package's own packaging/deb/build.sh, and installs it
#   2. installs gateway.yml (`sekimore-vm gw-config`: one tenant per wire, found by MAC)
#   3. creates each wire's TAP at boot, down and without an address, before sekimore-gw starts:
#      the gateway moves it into the tenant's namespace (lan0) behind its guard and brings it up;
#      the wire's forwarder then attaches to it inside that namespace
#   4. installs the guest agent (agent.sh next to this, with its source in agent/): it takes over the
#      control port, and hands sekimore-gw the host's stream of signatures and
#      its requests to the API
#   5. removes the toolchain and the build. No Docker in this VM.
# Inputs in /opt/sekivm/image/: pin.env (COMMIT, TARBALL_URL, TARBALL_SHA256), gateway.yml, agent.sh.
# With DEB_SHA256 in pin.env, step 1 installs sekimore-gw.deb next to it instead: the package
# image/build/gw-cross.sh cross-built from the same pin, for an arm64 image built under emulation
# (Issue #257). It is checked against that sha256, DEB_COMMIT against COMMIT, and DEB_RUSTC (the
# Debian version of the rustc that built it) against this image's; DEB_FROM names it.
# SEKIVM_TEST_ROOT: a folder in place of / for the paths above, for image/build/test_build.py only:
# as root (the VM), it stops.
# The wires: /etc/sekivm/wire-<name>.env (PORT, MAC, MTU) from the guest provisioning.
# Writes "ok <detail>" or "FAIL <why>" to /var/lib/sekivm/gw-image; the log is
# /var/log/sekivm-gw-image.log.
set -u
TR=${SEKIVM_TEST_ROOT:-}
[ -z "$TR" ] || [ "$(id -u)" != 0 ] || { echo "provision.sh: SEKIVM_TEST_ROOT is for the tests, not as root" >&2; exit 2; }
here=$TR/opt/sekivm/image
out=$TR/var/lib/sekivm/gw-image
mkdir -p "$TR/var/lib/sekivm"
rm -f "$out"
# whatever ends the script (set -u, the OOM killer), the host gets an answer
trap '[ -s "$out" ] || echo "FAIL exited early (line $LINENO)" > "$out"' EXIT
exec >> "$TR/var/log/sekivm-gw-image.log" 2>&1
log() { echo "gw-image: $*"; }
# shellcheck source=/dev/null
. "$TR/usr/local/lib/sekivm/again.sh"
export AGAIN_LOG=$TR/var/log/sekivm-gw-image.log
fail() { set -- "$*$(no_network)"; log "FAIL $*"; echo "FAIL $*" > "$out"; exit 1; }
t0=$(date +%s)
pin() { sed -n "s/^$1=//p" "$here/pin.env"; }
COMMIT=$(pin COMMIT); TARBALL_URL=$(pin TARBALL_URL); TARBALL_SHA256=$(pin TARBALL_SHA256)
DEB_SHA256=$(pin DEB_SHA256); DEB_FROM=$(pin DEB_FROM); DEB_RUSTC=$(pin DEB_RUSTC); DEB_COMMIT=$(pin DEB_COMMIT)
[ -f "$here/gateway.yml" ] || fail "no $here/gateway.yml"
case $COMMIT in *[!0-9a-f]*|'') fail "bad COMMIT in pin.env" ;; esac
case $TARBALL_SHA256 in *[!0-9a-f]*|'') fail "bad TARBALL_SHA256 in pin.env" ;; esac
case $TARBALL_URL in https://github.com/sekimore/sekimore-gw/archive/"$COMMIT".tar.gz) ;; *) fail "TARBALL_URL is not the archive of $COMMIT" ;; esac

build_pkgs="cargo rustc gcc libc6-dev binutils"
b=/var/tmp/sekimore-gw-build
# the toolchain either way: the guest agent is built here too (step 4)
# shellcheck disable=SC2086 # a list of packages
packages() { apt-get -q update && DEBIAN_FRONTEND=noninteractive apt-get -q install -y --no-install-recommends $build_pkgs curl ca-certificates; }
again 5 packages || fail "apt-get install $build_pkgs"
t_apt=$(date +%s)
# what of that was the downloads: "<lists>, <packages>", as apt says it
fetched=$(sed -n 's/^Fetched \(.*\) (.*/\1/p' "$TR/var/log/sekivm-gw-image.log" | paste -sd, - | sed 's/,/, /g')
if [ -n "$DEB_SHA256" ]; then
  # the cross-built package: checked, then apt installs it with its dependencies
  case $DEB_SHA256 in *[!0-9a-f]*) fail "bad DEB_SHA256 in pin.env" ;; esac
  [ ${#DEB_SHA256} = 64 ] || fail "bad DEB_SHA256 in pin.env"
  deb=$here/sekimore-gw.deb
  echo "$DEB_SHA256  $deb" | sha256sum -c --quiet || fail "sekimore-gw.deb is not the given one (sha256 $(sha256sum "$deb" | cut -d' ' -f1))"
  [ "$(dpkg-deb -f "$deb" Package)" = sekimore-gw ] || fail "sekimore-gw.deb is not sekimore-gw"
  [ "$(dpkg-deb -f "$deb" Architecture)" = "$(dpkg --print-architecture)" ] || fail "sekimore-gw.deb is for $(dpkg-deb -f "$deb" Architecture)"
  # from this pin, with the rustc of this image's snapshot (what would have built it here)
  [ "$DEB_COMMIT" = "$COMMIT" ] || fail "sekimore-gw.deb was made from ${DEB_COMMIT:-?}, not $COMMIT"
  rustc_here=$(dpkg-query -W -f '${Version}' rustc 2>/dev/null)
  [ -n "$DEB_RUSTC" ] && [ "$DEB_RUSTC" = "$rustc_here" ] || fail "sekimore-gw.deb was made with rustc ${DEB_RUSTC:-?}, not this image's ${rustc_here:-?}"
  DEBIAN_FRONTEND=noninteractive again 3 apt-get -q install -y "$deb" || fail "apt-get install sekimore-gw.deb"
  made="cross-built ($DEB_FROM), sha256 $DEB_SHA256"
else
  rm -rf "${b:?}"; mkdir -p "$b"
  again 3 curl -fsSL --proto '=https' --retry 3 --retry-max-time 300 --connect-timeout 20 -m 300 -o "$b/src.tar.gz" "$TARBALL_URL" || fail "download $TARBALL_URL"
  echo "$TARBALL_SHA256  $b/src.tar.gz" | sha256sum -c --quiet || fail "the source archive is not the pinned one (sha256 $(sha256sum "$b/src.tar.gz" | cut -d' ' -f1))"
  tar -xzf "$b/src.tar.gz" -C "$b" || fail "unpack the source"
  src=$b/sekimore-gw-$COMMIT
  [ -f "$src/packaging/deb/build.sh" ] || fail "no packaging/deb/build.sh in the source"
  log "building sekimore-gw $COMMIT with $(rustc --version)"
  # the service, and the command for the containers, which the package has too
  export CARGO_HOME=$b/cargo
  crates() ( cd "$src" && cargo fetch -q --locked --target "$(rustc -vV | sed -n 's/^host: //p')" )
  again 3 crates || fail "cargo fetch"
  deb=$(set -o pipefail; cd "$src" && bash packaging/deb/build.sh | tail -n 1) || fail "packaging/deb/build.sh ($(rustc --version))"
  t_build=$(date +%s)
  [ -f "$src/$deb" ] || fail "no package from build.sh ($deb)"
  # apt installs the package's dependencies (iproute2, nftables) as well
  DEBIAN_FRONTEND=noninteractive again 3 apt-get -q install -y "$src/$deb" || fail "apt-get install $(basename "$deb")"
  made="built in $((t_build - t_apt))s with Debian's rustc"
fi
# the package starts the service with its default configuration (no tenants): stop it until
# the wires exist at the next boot
systemctl stop sekimore-gw.service

install -m 0644 "$here/gateway.yml" /etc/sekimore-gw/gateway.yml
chk=$(sekimore-gw config check /etc/sekimore-gw/gateway.yml 2>&1) || fail "config check: $chk"

# the wires' MACs, and the tenant of each (gateway.yml as gw-config writes it: name, then mac)
macs=
for f in /etc/sekivm/wire-*.env; do
  [ -f "$f" ] || fail "no /etc/sekivm/wire-*.env: the guest provisioning did not run with wires"
  w=${f##*/wire-}; w=${w%.env}
  mac=$(sed -n 's/^MAC=//p' "$f")
  tenant=$(awk -v m="\"$mac\"" '$1 == "-" && $2 == "name:" { n = $3 } $1 == "mac:" && $2 == m && n != "" { print n; exit }' /etc/sekimore-gw/gateway.yml)
  [ -n "$tenant" ] || fail "wire $w ($mac) has no tenant in gateway.yml"
  sed -i '/^TENANT=/d' "$f"
  echo "TENANT=$tenant" >> "$f"
  macs="$macs $mac"
done

# networkd: leave the wires alone (the package's example, with these MACs)
install -d /etc/systemd/network
{ echo '# sekimore-vm: the wires belong to sekimore-gw'; echo '[Match]'; echo "MACAddress=${macs# }"; echo; echo '[Link]'; echo 'Unmanaged=yes'; } \
  > /etc/systemd/network/10-sekimore-gw-wire.network

# udev must not give the TAPs a MAC of its own (MACAddressPolicy=persistent) after ours
{ echo '# sekimore-vm: the wires keep the MAC wire-taps.sh gives them'; echo '[Match]'; echo 'OriginalName=wire-*'; echo; echo '[Link]'; echo 'MACAddressPolicy=none'; } \
  > /etc/systemd/network/10-sekivm-wire.link

install -d /usr/local/lib/sekivm
cat > /usr/local/lib/sekivm/wire-taps.sh <<'EOF'
#!/bin/sh
# Each wire's TAP, persistent, down and without an address, for sekimore-gw to take. A TAP that
# is already there (in this namespace or moved into a tenant's) is left as it is.
set -eu
has_mac() {
  ip -o link show | grep -qi "link/ether $1 " && return 0
  for ns in $(ip netns list 2>/dev/null | awk '{ print $1 }'); do
    ip -n "$ns" -o link show 2>/dev/null | grep -qi "link/ether $1 " && return 0
  done
  return 1
}
for f in /etc/sekivm/wire-*.env; do
  w=${f##*/wire-}; w=${w%.env}
  MAC=$(sed -n 's/^MAC=//p' "$f"); MTU=$(sed -n 's/^MTU=//p' "$f")
  has_mac "$MAC" && continue
  ip tuntap add dev "wire-$w" mode tap
  ip link set dev "wire-$w" address "$MAC" mtu "$MTU"
  ip -o link show dev "wire-$w" | grep -qi "link/ether $MAC " || { echo "wire-$w does not have $MAC" >&2; exit 1; }
done
EOF
chmod 0755 /usr/local/lib/sekivm/wire-taps.sh
cat > /usr/local/lib/sekivm/wire-ready.sh <<'EOF'
#!/bin/sh
# Waits (10 s at most) until the gateway has put the wire's TAP into the tenant's namespace as
# lan0, with its MAC, and brought it up behind the guard: the forwarder must not create or bring
# up lan0 itself. Usage: wire-ready.sh <tenant> <mac>
i=0
while [ $i -lt 100 ]; do
  ip -n "gwt-$1" -o link show lan0 2>/dev/null | grep -i "link/ether $2 " | grep -q '[<,]UP[,>]' && exit 0
  sleep 0.1; i=$((i + 1))
done
echo "lan0 with $2 is not up in gwt-$1" >&2
exit 1
EOF
chmod 0755 /usr/local/lib/sekivm/wire-ready.sh
cat > /etc/systemd/system/sekivm-wire-taps.service <<'EOF'
[Unit]
Description=sekimore-vm: the wires' TAP devices for sekimore-gw (down, no address)
After=systemd-modules-load.service
Before=sekimore-gw.service

[Service]
Type=oneshot
RemainAfterExit=yes
ExecStart=/usr/local/lib/sekivm/wire-taps.sh

[Install]
WantedBy=multi-user.target
EOF
install -d /etc/systemd/system/sekimore-gw.service.d
cat > /etc/systemd/system/sekimore-gw.service.d/sekivm-wires.conf <<'EOF'
# sekimore-vm: the wires' TAPs exist (down) before the gateway looks for them by MAC
[Unit]
Requires=sekivm-wire-taps.service
After=sekivm-wire-taps.service
EOF
# the forwarder attaches to the TAP inside the tenant's namespace, once the gateway moved it
install -d /etc/systemd/system/sekivm-fwd@.service.d
cat > /etc/systemd/system/sekivm-fwd@.service.d/sekivm-gw.conf <<'EOF'
# sekimore-vm gw VM: wire %i's TAP is lan0 in the tenant's namespace (sekimore-gw put it there)
[Unit]
Wants=sekimore-gw.service
After=sekimore-gw.service
# retried every second until the tenant's namespace is there, without giving up
StartLimitIntervalSec=0

[Service]
ExecStartPre=/usr/local/lib/sekivm/wire-ready.sh ${TENANT} ${MAC}
ExecStart=
ExecStart=/usr/sbin/ip netns exec gwt-${TENANT} /usr/local/bin/sekivm-cable fwd -connect vsock:2:${PORT} -dev lan0 -mac ${MAC} -mtu ${MTU} -state /run/sekivm/fwd-%i.state
EOF
systemctl daemon-reload
systemctl enable sekivm-wire-taps.service sekimore-gw.service >/dev/null 2>&1 || fail "systemctl enable"
v=$(systemd-analyze verify sekimore-gw.service sekivm-wire-taps.service sekivm-fwd@a.service 2>&1 | grep -v '^$' | head -n 3)
[ -z "$v" ] || log "systemd-analyze verify: $v"

# the guest agent, from the next boot on
agent=$here/agent.sh
bash "$agent" build || fail "building the guest agent"
bash "$agent" install /run/sekimore-gw/signing.sock /run/sekimore-gw/api.sock || fail "installing the guest agent"

# the toolchain and the build go, and the guest provisioning's measuring tools; python3 stays
# (cloud-init's; the acceptance rows use it)
# shellcheck disable=SC2086 # a list of packages
DEBIAN_FRONTEND=noninteractive apt-get -q purge -y --autoremove $build_pkgs iperf3 socat jq >/dev/null || log "purging the toolchain failed"
apt-get -q clean
rm -rf "$b"
if command -v docker >/dev/null || command -v dockerd >/dev/null || command -v containerd >/dev/null; then fail "a container runtime is installed"; fi
for c in cargo rustc gcc cc; do command -v "$c" >/dev/null && fail "$c is still installed"; done
t_boot=$(date +%s)
bash "$(dirname "$0")/boot.sh" || fail "boot.sh"
t_kernel=$(date +%s)
sync
ver=$(dpkg-query -W -f '${Version}' sekimore-gw)
echo "ok sekimore-gw $ver ($COMMIT) $made, apt $((t_apt - t0))s ($fetched), kernel and boot $((t_kernel - t_boot))s, total $(($(date +%s) - t0))s; $chk" > "$out"
log "$(cat "$out")"
