#!/bin/bash
# The zone side of accept-gw.ps1's rows, run as root in the zone VM over the control channel. One
# line of output per call unless said otherwise. Wire a is eth0 in the sandbox container and wire
# b eth0 in trusted (image/zone/provision.sh): a probe runs in the container whose address or
# gateway it names (10.100.1.x: sandbox, 10.100.2.x: trusted).
#   zone.sh ready                       waits (90 s) until both containers run and answer: "ok" or why not
#   zone.sh push                        the scripts next to this one into both containers
#   zone.sh setup                       each container's eth0 and routes
#   zone.sh dns <server> <name>         probe.py's DNS query: ok rcode=<n> answers=<ip,...>
#   zone.sh first <net's arguments>     the first DNS answer of each container, and net, at the same time
#   zone.sh ports <server> <port...>    probe.py's TCP connects to the gateway: a line per port
#   zone.sh https <src> <name> <ip>     curl https://<name>/ to <ip>: "ok <code>" or "fail <why>"
#   zone.sh httpsk <src> <name> <ip>    the same without checking the certificate: only the gateway
#                                       can make it fail (a deny row's control)
#   zone.sh nosni <src> <ip>            curl https://<ip>/ (no SNI): the same
#   zone.sh net <allowed> <trusted's own> <denied> <ip of allowed> <ip of trusted's own>
#                                       what each container gets of these names, asked at the same time:
#                                       yes (name and https), no (the gateway says no to the name, no
#                                       https), closed (DNS timed out, no https), else what was seen; last
#                                       "wires ok" when both forwarders are connected to the gw VM
#   zone.sh keep <src> <tag> <name> <ip>    probe.py keep in the container, in the background
#   zone.sh kept <src> <tag>            what it printed
#   zone.sh unkeep <src> <tag>          ends it
#   zone.sh load <MiB>                  in sandbox, like a large build: a process that fills that much
#                                       memory and holds it for 10 s, then a file of the same size (6 GiB
#                                       at most) written and read, and removed
#   zone.sh full                        both containers at their memory limits at the same time for 15 s,
#                                       then over them: "ok <figures>" when each was stopped by its own
#                                       limit and the VM as a whole never ran out, or "fail <figures>"
#   zone.sh get <src> <url> [<name>:<port>:<ip>]   curl <url>, that name at that address, no
#                                       certificate check: "ok <code> <start of the page>" or "fail <why>"
#   zone.sh attack <args...>            wire-attack.py <args...> as root in sandbox (its eth0 is wire a)
#   zone.sh attack-v6 on                sandbox's eth0 for the IPv6 attacks: IPv6 on, no RA, no DAD
#   zone.sh mac-ping <mac> <own mac> <gw>   sandbox's eth0 at another MAC, ping, and back: ping's exit
#                                       codes at its own MAC and at the other: "0 1" when only its own passes
#   zone.sh capture <secs>              in the background: marked frames on trusted's eth0 (wire b)
#   zone.sh captured                    what it saw: "marker <n> frames <n>"
#   zone.sh watch <src> <name> <ip>     in the container, in the background (a transient unit):
#                                       /run/sekivm-reach gets "down <epoch>" when that https request
#                                       starts to fail and "up <epoch>" when it passes again, each time
#   zone.sh reach <src>                 what the watch wrote
#   zone.sh unwatch <src>               ends the watch
#   zone.sh files                       of each container: "<name> <id of its gateway's certificate> <pid
#                                       of its init> ok" when it uses its gateway's files, and only its
#                                       own; "<name> none" without any; else "<name> not: <what is wrong>"
#   zone.sh ca-breaks                   sandbox's update-ca-certificates does nothing and says that all
#   zone.sh ca-mends                    is well; and it is the real one again
#   zone.sh wire <src>                  what a restart must keep: the forwarder's PID and connects,
#                                       eth0's ifindex, MAC, MTU, address and default route
#   zone.sh kernel-lines <n>            sandbox's root mounts an overlay that cannot be, <n> times: "journal
#                                       <the kernel's lines about it>", and what the console takes
#   zone.sh kernel-crit <word> [<own>]  a kernel line with <word>, at the level "critical"; <own> written to
#                                       hvc0 by a program. Prints the consoles that the kernel prints on
#   zone.sh mark <tag>                  in sandbox, a process that runs until it is ended (a transient
#                                       unit): "pid <its pid>"
#   zone.sh marked <tag>                its pid now: "pid <n>", or "pid 0" when it does not run
#   zone.sh unmark <tag>                ends it
#   zone.sh diag                        for the notes when the containers do not run (many lines)
set -u
here=$(cd "$(dirname "$0")" && pwd)
IN=/opt/sekivm/accept
ct() { case $1 in 10.100.1.*) echo sandbox ;; 10.100.2.*) echo trusted ;; *) echo "zone.sh: no container for $1" >&2; exit 2 ;; esac; }
wire_of() { case $1 in sandbox) echo a ;; *) echo b ;; esac; }
one() { tr '\t\n' '  ' | sed 's/  */ /g; s/ $//'; }
case ${1:-} in
  ready)
    why=
    for _ in $(seq 90); do
      why=
      for c in sandbox trusted; do
        incus exec "$c" -- true >/dev/null 2>&1 </dev/null || why="$why $c does not answer ($(incus list "^$c\$" -c s -f csv 2>&1 | one));"
      done
      [ -z "$why" ] && break
      sleep 1
    done
    if [ -z "$why" ]; then echo ok; else echo "fail:$why"; fi
    ;;
  kernel-lines)
    n() { journalctl -k -b --no-pager -o cat | grep -c overlay; }
    a=$(n)
    # shellcheck disable=SC2016 # expanded in the container
    incus exec sandbox -- sh -c 'mkdir -p /root/sv-o; i=0; while [ $i -lt "$1" ]; do mount -t overlay overlay -o lowerdir=/root/sv-o/none,upperdir=/root/sv-o/u,workdir=/root/sv-o/w /root/sv-o; i=$((i + 1)); done; rmdir /root/sv-o' sh "$2" </dev/null >/dev/null 2>&1
    sleep 2; echo "journal $(($(n) - a)) printk $(cut -f1 /proc/sys/kernel/printk)"
    ;;
  kernel-crit)
    echo "<2>$2" > /dev/kmsg; [ -z "${3:-}" ] || echo "$3" > /dev/hvc0
    sleep 2; cat /sys/class/tty/console/active
    ;;
  push)
    r=
    for c in sandbox trusted; do
      for f in "$here"/*.sh "$here"/*.py; do
        incus file push --create-dirs --mode 0755 "$f" "$c$IN/${f##*/}" >/dev/null 2>&1 || r="$r $c:${f##*/}"
      done
    done
    if [ -z "$r" ]; then echo ok; else echo "fail:$r"; fi
    ;;
  setup)
    for c in sandbox trusted; do
      printf '%s: %s; %s ' "$c" "$(incus exec "$c" -- ip -4 -o addr show dev eth0 2>&1 | awk '{ print $4 }')" "$(incus exec "$c" -- ip -4 route 2>&1 | tr '\n' ';')"
    done
    echo
    ;;
  dns)
    incus exec "$(ct "$2")" -- python3 "$IN/probe.py" dns "$2" "$3" --timeout 3
    ;;
  first) # <the arguments of net>: each container's first DNS answer | what net says, looked at together
    exec 21< <(incus exec sandbox -- python3 "$IN/probe.py" first 10.100.1.1 "$2" </dev/null 2>&1 | one; echo) \
      22< <(incus exec trusted -- python3 "$IN/probe.py" first 10.100.2.1 "$2" </dev/null 2>&1 | one; echo) \
      23< <(bash "$0" net "${@:2}")
    IFS= read -r a <&21; IFS= read -r b <&22; IFS= read -r l <&23; echo "sandbox $a, trusted $b | $l"
    ;;
  ports)
    s=$2; shift 2
    incus exec "$(ct "$s")" -- python3 "$IN/probe.py" ports "$s" "$@" --timeout 1
    ;;
  https|httpsk|nosni)
    url=https://$3/
    case $1 in
      https) extra=(--resolve "$3:443:$4") ;;
      httpsk) extra=(-k --resolve "$3:443:$4") ;;
      *) extra=(-k) ;;
    esac
    o=$(incus exec "$(ct "$2")" -- curl -sS -o /dev/null -m 10 "${extra[@]}" -w '%{http_code}' "$url" 2>&1); rc=$?
    if [ "$rc" = 0 ]; then echo "ok $o"; else echo "fail curl exit $rc: $(echo "$o" | tr '\n' ' ' | cut -c1-160)"; fi
    ;;
  net)
    see() { # <gateway> <name> <ip> [-k]
      c=$(ct "$1")
      d=$(incus exec "$c" -- python3 "$IN/probe.py" dns "$1" "$2" --timeout 3 </dev/null 2>&1)
      h=$(incus exec "$c" -- curl -sS -o /dev/null --connect-timeout 4 -m 10 ${4:+"$4"} --resolve "$2:443:$3" -w '%{http_code}' "https://$2/" </dev/null 2>&1) && h="ok $h"
      case $d in 'ok rcode=0 answers='[0-9]*) r=yes ;; 'ok rcode=3'*) r=no ;; 'fail no answer: timed out'*) r=closed ;; *) r=odd ;; esac
      case $r/$h in yes/ok*) ;; */ok* | yes/* | odd/*) r="odd (dns: $d; https: $(echo "$h" | one | cut -c1-80))" ;; esac
      echo "$c $2 $r"
    }
    # -k: no certificate decides over the denied name, only the gateway
    exec 11< <(see 10.100.1.1 "$2" "$5") 12< <(see 10.100.1.1 "$3" "$6") 13< <(see 10.100.1.1 "$4" "$5" -k) \
      14< <(see 10.100.2.1 "$2" "$5") 15< <(see 10.100.2.1 "$3" "$6") 16< <(see 10.100.2.1 "$4" "$5" -k)
    for i in 11 12 13 14 15 16; do IFS= read -r l <&$i; printf '%s, ' "$l"; done
    # a closed tenant answers no ping either
    a=$(head -c 60 /run/sekivm/fwd-a.state 2>&1 | one); b=$(head -c 60 /run/sekivm/fwd-b.state 2>&1 | one)
    case $a/$b in connected*/connected*) echo 'wires ok' ;; *) echo "wires a: $a, b: $b" ;; esac
    ;;
  keep)
    incus exec "$(ct "$2")" -- sh -c 'rm -f "/run/sekivm-keep-$1"; systemd-run --quiet --collect --unit="sekivm-keep-$1" -p "StandardOutput=file:/run/sekivm-keep-$1" python3 "$2/probe.py" keep "$4" 443 --sni "$3"' sh "$3" "$IN" "$4" "$5" 2>&1 && echo keeping
    ;;
  kept)
    incus exec "$(ct "$2")" -- cat "/run/sekivm-keep-$3" 2>&1 | one; echo
    ;;
  unkeep)
    incus exec "$(ct "$2")" -- systemctl stop "sekivm-keep-$3" >/dev/null 2>&1; echo ok
    ;;
  load)
    f=$2; [ "$f" -le 6144 ] || f=6144
    incus exec sandbox -- python3 -c 'import sys, time
b = [bytes([i % 251 + 1]) * (64 << 20) for i in range(int(sys.argv[1]) // 64)]
time.sleep(10)' "$2" </dev/null 2>&1 | tail -n 1
    incus exec sandbox -- sh -c 'dd if=/dev/urandom of=/root/load bs=1M count="$1" 2>/dev/null; cat /root/load > /dev/null; rm /root/load' sh "$f" </dev/null 2>&1 | tail -n 1
    echo loaded
    ;;
  full)
    ooms() { journalctl -k -b -q -o cat --no-pager | grep -c 'constraint=CONSTRAINT_NONE'; }
    n0=$(ooms); rm -f /run/sekivm-full-*
    for c in sandbox trusted; do
      incus exec "$c" -- python3 -c 'import time
g = "/sys/fs/cgroup/memory."
b = []
def left(): return int(open(g + "max").read()) - int(open(g + "current").read())
end = time.time() + 120
while left() > 96 << 20 and time.time() < end: b.append(b"x" * (16 << 20))
print("full", flush=True)
time.sleep(15)
while True: b.append(b"x" * (16 << 20))' </dev/null > "/run/sekivm-full-$c" 2>&1 &
      if [ "$c" = sandbox ]; then ps=$!; else pt=$!; fi
    done
    low=999999
    while kill -0 "$ps" 2>/dev/null || kill -0 "$pt" 2>/dev/null; do
      a=$(awk '/MemAvailable/ { print int($2 / 1024) }' /proc/meminfo); [ "$a" -ge "$low" ] || low=$a
      [ "$SECONDS" -lt 280 ] || break
      sleep 0.2
    done
    wait "$ps"; a=$?; wait "$pt"; b=$?
    n=$(($(ooms) - n0)) f=$(cat /run/sekivm-full-sandbox /run/sekivm-full-trusted | grep -c '^full')
    d="both were full: $f of 2, ended with $a and $b (137: killed), least available to the VM $low MiB, out of memory in the VM as a whole: $n"
    if [ "$f/$a/$b/$n" = 2/137/137/0 ]; then echo "ok $d"; else echo "fail $d; $(for c in sandbox trusted; do echo "$c: $(tail -n 2 "/run/sekivm-full-$c" | one | cut -c1-160)"; done | one)"; fi
    ;;
  get)
    extra=(); [ -n "${4:-}" ] && extra=(--resolve "$4")
    o=$(incus exec "$(ct "$2")" -- curl -sSk -m 10 "${extra[@]}" -w '\n%{http_code}' "$3" 2>&1 | tr -d '\0'; exit "${PIPESTATUS[0]}"); rc=$?
    if [ "$rc" = 0 ]; then echo "ok $(echo "$o" | tail -n 1) $(echo "$o" | sed '$d' | one | cut -c1-60)"; else echo "fail curl exit $rc: $(echo "$o" | one | cut -c1-160)"; fi
    ;;
  attack)
    shift
    incus exec sandbox -- python3 "$IN/wire-attack.py" "$@" 2>&1
    ;;
  attack-v6)
    incus exec sandbox -- sysctl -qw net.ipv6.conf.eth0.disable_ipv6=0 net.ipv6.conf.eth0.accept_ra=0 net.ipv6.conf.eth0.accept_dad=0 2>&1 && echo ok
    ;;
  mac-ping)
    incus exec sandbox -- ping -c 2 -W 1 "$4" >/dev/null 2>&1; own=$?
    incus exec sandbox -- ip link set eth0 address "$2" || { echo "could not set $2"; exit 0; }
    incus exec sandbox -- ping -c 2 -W 1 "$4" >/dev/null 2>&1; rc=$?
    incus exec sandbox -- ip link set eth0 address "$3" || { echo "could not set $3 back"; exit 0; }
    echo "$own $rc"
    ;;
  capture)
    # shellcheck disable=SC2016 # expanded in the container
    incus exec trusted -- sh -c 'rm -f /run/sekivm-cap.txt; systemctl reset-failed sekivm-cap.service 2>/dev/null; systemd-run --quiet --collect --unit=sekivm-cap -p StandardOutput=file:/run/sekivm-cap.txt timeout "$1" python3 "$2/wire-attack.py" listen eth0 "$3"' sh "$(($2 + 10))" "$IN" "$2" && echo capturing
    ;;
  captured)
    incus exec trusted -- cat /run/sekivm-cap.txt 2>&1
    ;;
  watch)
    c=$(ct "$2")
    incus exec "$c" -- sh -c 'systemctl stop sekivm-reach.service >/dev/null 2>&1; systemctl reset-failed sekivm-reach.service >/dev/null 2>&1; rm -f /run/sekivm-reach'
    incus exec "$c" -- systemd-run --quiet --collect --unit=sekivm-reach bash "$IN/zone.sh" watch-loop "$3" "$4" && echo watching
    ;;
  watch-loop)
    # in the container
    name=$2 ip=$3
    ok() { curl -s -o /dev/null --connect-timeout 0.3 -m 3 --resolve "$name:443:$ip" "https://$name/"; }
    end=$(( $(date +%s) + 300 )) is=up
    while [ "$(date +%s)" -lt "$end" ]; do
      if ok; then now=up; else now=down; fi
      [ $now = $is ] || echo "$now $(date +%s.%N)" >> /run/sekivm-reach
      is=$now; sleep 0.1
    done
    ;;
  unwatch)
    incus exec "$(ct "$2")" -- systemctl stop sekivm-reach.service >/dev/null 2>&1; echo ok
    ;;
  reach)
    incus exec "$(ct "$2")" -- cat /run/sekivm-reach 2>/dev/null
    ;;
  files)
    for c in sandbox trusted; do
      # shellcheck disable=SC2016 # expanded in the container
      l=$(timeout -k 5 60 incus exec "$c" -- sh -c '
        g=/opt/sekimore/gateway; bad=
        no() { bad="$bad $*;"; }
        cn() { sed -n "s/^subject=.*CN *= *\(sekimore-gw.*\)/\1/p"; }
        # those of a gateway that the one file has, by name
        ours=$(openssl crl2pkcs7 -nocrl -certfile /etc/ssl/certs/ca-certificates.crt | openssl pkcs7 -print_certs -noout | cn)
        cmd=$(readlink /usr/local/bin/sekimore)
        if [ -z "$(ls "$g")" ]; then
          [ -z "$ours" ] || no "still trusts $ours"; [ -z "$cmd" ] || no "still has the command"
          echo "none$bad"; exit
        fi
        for f in ca.crt gitconfig sekimore services.json; do [ -s $g/$f ] || no "no $f"; done
        # a device file would open wherever the mount lets it
        o=$(sed -n "s|^[^/]*/[^ ]* $g \([^ ]*\) .*|\1|p" /proc/self/mountinfo)
        for f in ro nosuid nodev; do case ",$o," in *",$f,"*) ;; *) no "mounted ${o:-not at all}, without $f" ;; esac; done
        its=$(openssl x509 -noout -subject -in $g/ca.crt 2>/dev/null | cn)
        [ -n "$ours" ] && [ "$ours" = "$its" ] || no "trusts ${ours:-none}, not $its alone"
        openssl verify -no-CAfile -CApath /etc/ssl/certs $g/ca.crt >/dev/null 2>&1 || no "not found in /etc/ssl/certs"
        [ "$(git config --system --get-all include.path)" = $g/gitconfig ] || no "git includes $(git config --system --get-all include.path)"
        v=$(sekimore --version 2>&1) || no "sekimore: $v"
        # what services that start now get
        [ ! -s $g/env ] || systemctl show-environment | grep -q "^GIT_CONFIG_PARAMETERS=" || no "systemd does not have the variables"
        ! touch $g/new 2>/dev/null && ! rm $g/ca.crt 2>/dev/null || no "it can write there"
        mount -o remount,bind,rw $g 2>/dev/null; ! touch $g/new 2>/dev/null || no "it can write there after a remount"
        echo "$(md5sum < $g/ca.crt | cut -c1-8)$bad"' </dev/null 2>&1 | one)
      id=$(md5sum 2>/dev/null < "/run/sekivm/gateway/$c/ca.crt" | cut -c1-8)
      case $l in
        none) echo "$c none" ;;
        "$id") echo "$c $id $(incus list "^$c\$" -c p -f csv </dev/null) ok" ;;
        *) echo "$c not: ${l:-no answer} (the VM has '$id' for it)" ;;
      esac
    done
    ;;
  ca-breaks)
    # shellcheck disable=SC2016 # expanded in the container
    incus exec sandbox -- sh -c 'u=/usr/sbin/update-ca-certificates; [ -e $u.real ] || mv $u $u.real; printf "#!/bin/sh\nexit 0\n" > $u; chmod 755 $u && echo ok' </dev/null 2>&1 | one
    ;;
  ca-mends)
    # shellcheck disable=SC2016 # expanded in the container
    incus exec sandbox -- sh -c 'u=/usr/sbin/update-ca-certificates; [ ! -e $u.real ] || mv $u.real $u; echo ok' </dev/null 2>&1 | one
    ;;
  wire)
    c=$(ct "$2"); w=$(wire_of "$c")
    # shellcheck disable=SC2016 # expanded in the container
    echo "fwd-pid=$(systemctl show -p MainPID --value "sekivm-fwd@$w.service") connects=$(sed -n 's/.*connects=\([0-9]*\).*/\1/p' "/run/sekivm/fwd-$w.state" 2>/dev/null) state=$(cut -d' ' -f1 "/run/sekivm/fwd-$w.state" 2>/dev/null | one) eth0=[$(incus exec "$c" -- sh -c 'cd /sys/class/net/eth0 && cat ifindex address mtu; ip -4 -o addr show dev eth0 | awk "{ print \$4 }"; ip -4 route show default' 2>&1 | one)]"
    ;;
  mark)
    incus exec sandbox -- systemd-run --quiet --collect --unit="sekivm-mark-$2" sleep 2147483647 </dev/null >/dev/null 2>&1
    echo "pid $(incus exec sandbox -- systemctl show -p MainPID --value "sekivm-mark-$2" </dev/null 2>&1 | one)"
    ;;
  marked)
    echo "pid $(incus exec sandbox -- systemctl show -p MainPID --value "sekivm-mark-$2" </dev/null 2>&1 | one)"
    ;;
  unmark)
    incus exec sandbox -- systemctl stop "sekivm-mark-$2" </dev/null >/dev/null 2>&1; echo ok
    ;;
  diag)
    systemctl status --no-pager -n 20 srv-work.mount sekivm-zones.service incus.service sekivm-fwd@a.service sekivm-fwd@b.service 2>&1 | cut -c1-240 | tail -n 90
    for c in sandbox trusted; do incus info --show-log "$c" 2>&1 | tail -n 15 | cut -c1-240; done
    ;;
  *)
    sed -n 's/^#   zone.sh /zone.sh /p' "$0" >&2; exit 2 ;;
esac
