#!/bin/bash
# test/tap-incus-qemu.sh, in its VM: the onevm mode's wiring without OpenVMM. Unix sockets stand in
# for vsock: a relay, the gw side's forwarder in a netns (gw-a, 10.100.1.1), and the zone side's
# forwarder (TAP wire-a), which zone-setup.sh passes into an Incus container (nictype=physical).
# Rows: "TEST ..." in /root/test.log.
exec > /root/test.log 2>&1 < /dev/null
say() { echo "TEST $*"; }
B=/root/sekivm-cable
up() { for _ in $(seq 60); do "$@" >/dev/null 2>&1 && return 0; sleep 1; done; return 1; }
modprobe tun
$B relay -a /run/zone-a.sock -b /run/gw-a.sock -stats /run/relay.json 2>/root/relay.log &
sleep 1
ip netns add gwns
ip netns exec gwns ip link set lo up
ip netns exec gwns $B fwd -connect unix:/run/gw-a.sock -dev gw-a -mac 02:5e:c0:00:01:01 -addr 10.100.1.1/24 -state /run/fwd-gw.state 2>/root/fwd-gw.log &
fwd_zone() { $B fwd -connect unix:/run/zone-a.sock -dev wire-a -mac 02:5e:c0:00:01:02 -addr "$1" -state /run/fwd-zone.state 2>>/root/fwd-zone.log & }
fwd_zone 10.100.1.2/24
if up ping -c 1 -W 1 10.100.1.1; then say "bootstrap ok: the zone VM reaches 10.100.1.1 over wire-a"; else say "bootstrap FAILED: $(ip -br addr | tr '\n' ' ')"; fi
for f in /etc/subuid /etc/subgid; do echo 'root:1000000:1000000000' >> "$f"; done
systemctl start incus.socket incus.service
incus admin waitready --timeout 120
incus storage create default dir >/dev/null
incus profile device add default root disk path=/ pool=default >/dev/null
incus image import /root/meta.tar.gz /root/rootfs.tar --alias t >/dev/null
say "incus $(incus version | tr '\n' ' ')"
incus init t sandbox -c security.idmap.isolated=true -c security.nesting=true >/dev/null
# as zone-setup.sh: the bootstrap address goes, the TAP goes into the container
ip addr flush dev wire-a; ip link set wire-a down
if incus config device add sandbox eth0 nic nictype=physical parent=wire-a name=eth0 >/tmp/err 2>&1; then say "device add ok"; else say "device add FAILED $(tail -n 1 /tmp/err)"; fi
ct_ping() {
  incus exec sandbox -- sh -c 'ip addr replace 10.100.1.2/24 dev eth0 && ip link set eth0 up && ping -c 3 -W 2 10.100.1.1' >/tmp/ping 2>&1
}
if incus start sandbox 2>/tmp/err && sleep 5 && ct_ping; then say "physical tap ok: sandbox pings 10.100.1.1 over the TAP"
else say "physical tap FAILED $(tail -n 2 /tmp/err /tmp/ping | tr '\n' ' ')"; fi
if ip link show wire-a >/dev/null 2>&1; then say "vm-netns: wire-a still in the VM"; else say "vm-netns: wire-a gone from the VM"; fi
incus restart sandbox --timeout 60 2>/tmp/err; sleep 5
if ct_ping; then say "restart ok: sandbox pings again after incus restart"; else say "restart FAILED $(tail -n 2 /tmp/err /tmp/ping | tr '\n' ' ')"; fi
# the forwarder dies (and systemd restarts it): where is the TAP then?
pkill -f 'dev wire-a'; sleep 2
e=$(incus exec sandbox -- ip -br link show eth0 2>&1 | tr -s ' ' | cut -c1-40)
fwd_zone ""; sleep 3
v=$(ip -br link show wire-a 2>&1 | tr -s ' ' | cut -c1-40)
say "fwd restart: in sandbox eth0: ${e:-none}; in the VM: ${v:-none}"
if ct_ping; then say "after fwd restart: sandbox still pings"; else say "after fwd restart: sandbox cut off"; fi
# the way back without restarting the container: hand the new TAP over again
ip link set wire-a down
incus config device remove sandbox eth0 >/dev/null 2>&1
if incus config device add sandbox eth0 nic nictype=physical parent=wire-a name=eth0 >/tmp/err 2>&1 && ct_ping; then
  say "re-add ok: the new TAP handed over again (device remove + add), sandbox pings"
else say "re-add FAILED $(tail -n 2 /tmp/err /tmp/ping | tr '\n' ' ')"; fi
incus stop -f sandbox
say DONE
sync
systemctl poweroff
