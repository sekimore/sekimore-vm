#!/bin/bash
# SSH into containers made from somebody's Dockerfile: the script that ssh-proxy runs there
# (crates/cli/src/ssh/sshd.sh) with sshd of the app layer, in images of several kinds, and in one like
# our own. Without a VM; needs docker and ssh. Run by hand:
#   ssh.sh <docker volume with the app layer's tree>
# The containers are docker's and privileged, so it says nothing about the confinement in the zone VM.
set -u
here=$(cd "$(dirname "$0")/../.." && pwd)
layer=${1:?usage: ssh.sh <volume>}
id=sekivm-ssh-$$ bad=0
t=$(mktemp -d); trap 'docker rm -fv "$id" >/dev/null 2>&1; rm -r "${t:?}"' EXIT
ssh-keygen -q -t ecdsa -b 521 -N '' -C '' -f "$t/key"
cp "$here/crates/cli/src/ssh/sshd.sh" "$t/sshd.sh"
# as ssh-proxy does: the first line is the host key, the rest is ssh's
cat > "$t/proxy" <<E
#!/bin/bash
docker exec -i -u 0 $id /opt/sekimore/libexec/busybox sh -c "\$(cat $t/sshd.sh)" sh "\$(cat $t/key.pub)" 2>>$t/err | { IFS= read -r k; echo "zone \$k" > $t/known; exec cat; }
E
chmod +x "$t/proxy"
# the first value of an option counts. ${first[@]+...}: bash 3.2 of macOS calls an empty array unbound
first=()
s() {
  timeout 60 ssh -F none ${first[@]+"${first[@]}"} -o ProxyCommand="$t/proxy" -o UserKnownHostsFile="$t/known" -o GlobalKnownHostsFile=none -o StrictHostKeyChecking=yes \
    -o IdentityFile="$t/key" -o IdentitiesOnly=yes -o IdentityAgent=none -o LogLevel=ERROR "$@"
}
ck() { if [ "$2" = "$3" ]; then echo "  ok   $1"; else echo "  FAIL $1: '$2' (want '$3')"; bad=1; fi; }

# try <what> <SEKIVM_USER> <uid:gid:groups, name, home, shell wanted> <word on stderr wanted, or none> <docker run options...> ; Dockerfile on stdin
try() {
  local what=$1 user=$2 want=$3 word=$4 o hostkey; shift 4
  # uid:gid of the login, from what is wanted
  o=${want#*:}; o=${o%%:*}; case $want in 0:*) hostkey='600 0:0' ;; *) hostkey="640 0:$o" ;; esac
  echo "$what"
  docker build -q -t "$id-img" - >/dev/null || { bad=1; return; }
  docker run -d --privileged --name "$id" -v /var/lib/docker -e "SEKIVM_USER=$user" -e 'ODD=a "b" $(id) \d' -e PATH=/image/bin:/usr/local/bin:/usr/bin:/bin:/opt/sekimore/libexec/shell "$@" \
    --stop-signal PWR --entrypoint /opt/sekimore/init "$id-img" >/dev/null || { bad=1; return; }
  for _ in $(seq 60); do ! docker exec "$id" /opt/sekimore/libexec/busybox test -e /run/sekimore/dockerd.log 2>/dev/null || break; sleep 0.5; done
  : > "$t/err"
  # shellcheck disable=SC2016 # for the shell in the container
  ck "who, home, shell" "$(s dev@zone 'bb=/opt/sekimore/libexec/busybox; echo "$($bb id -u):$($bb id -g):$($bb id -G | $bb tr " " ,) $USER $HOME $SHELL"' 2>&1)" "$want"
  # shellcheck disable=SC2016
  ck "the container's variables, and none of the layer's" "$(s dev@zone 'echo "$ODD|$PATH|${LD_PRELOAD-}${SEKIVM_LOGIN-}"' 2>&1)" 'a "b" $(id) \d|/image/bin:/usr/local/bin:/usr/bin:/bin:/opt/sekimore/libexec/shell|'
  # shells: with no command, on a terminal and without one, and as VS Code asks for the environment
  # shellcheck disable=SC2016
  ck "PATH in a shell" "$(echo 'echo "P=$PATH"; exit' | s -T dev@zone 2>/dev/null | grep -c '^P=/image/bin:')" 1
  # shellcheck disable=SC2016
  ck "PATH in a shell on a terminal" "$({ sleep 2; echo 'echo "P=$PATH"; exit'; sleep 2; } | s -tt dev@zone 2>/dev/null | grep -c 'P=/image/bin:')" 1
  # shellcheck disable=SC2016
  ck "PATH in \$SHELL -lc and -ilc" "$(s dev@zone '"$SHELL" -lc "echo \"P=\$PATH\""; "$SHELL" -i -l -c "echo \"P=\$PATH\""' 2>/dev/null </dev/null | grep -c '^P=/image/bin:')" 2
  # as sekimore-vm shell starts it
  ck "PATH in a login shell by exec" "$(docker exec -i -u "${user%%:*}" "$id" /opt/sekimore/libexec/busybox sh -c 'sh=/bin/sh; [ -x $sh ] || sh=/opt/sekimore/libexec/shell/sh; exec $sh -lc "echo \"P=\$PATH\""' 2>/dev/null | grep -c '^P=/image/bin:')" 1
  s dev@zone 'exit 7' 2>/dev/null; ck "exit code" $? 7
  ck "a terminal" "$(s -tt dev@zone '[ -t 0 ] && [ -t 1 ] && echo yes' 2>&1 | tr -d '\r')" yes
  head -c 300000 /dev/urandom > "$t/data"
  s dev@zone '/opt/sekimore/libexec/busybox cat > /tmp/data' < "$t/data"
  printf 'get /tmp/data %s\n' "$t/back" | sftp -q -b - -F none -o ProxyCommand="$t/proxy" -o UserKnownHostsFile="$t/known" -o GlobalKnownHostsFile=none \
    -o IdentityFile="$t/key" -o IdentitiesOnly=yes -o IdentityAgent=none dev@zone >/dev/null 2>&1
  ck "bytes in, and out by sftp" "$(cmp "$t/data" "$t/back" 2>&1 && echo same)" same
  ck "-R is refused" "$(s -o ExitOnForwardFailure=yes -R 45871:127.0.0.1:1 dev@zone 'echo in' 2>/dev/null)" ''
  # held by three settings (AllowTcpForwarding, AllowStreamLocalForwarding, PermitListen): no single one
  # that is loosened shows here
  ck "-R of a socket is refused" "$(s -o ExitOnForwardFailure=yes -R /tmp/back.sock:127.0.0.1:1 dev@zone 'echo in' 2>/dev/null)" ''
  # shellcheck disable=SC2016
  ck "no X11" "$(first=(-o ForwardX11=yes -o ForwardX11Trusted=yes); DISPLAY=127.0.0.1:9 s dev@zone 'echo "${DISPLAY-none}"' 2>/dev/null)" none
  ck "a key is the only way in" "$(first=(-o PreferredAuthentications=none); s dev@zone 'echo in' 2>&1 | grep -o '(.*)')" '(publickey)'
  ck "the host key's rights" "$(docker exec "$id" /opt/sekimore/libexec/busybox stat -c '%a %u:%g' /run/sekimore/ssh/host)" "$hostkey"
  ck "the lock's rights" "$(docker exec "$id" /opt/sekimore/libexec/busybox stat -c '%a %u' /run/sekimore/ssh/lock)" "600 0"
  ck "no other user" "$(s nobody@zone 'echo in' 2>/dev/null)" ''
  # shellcheck disable=SC2016
  ck "no agent" "$(eval "$(ssh-agent)" >/dev/null; first=(-o IdentityAgent=SSH_AUTH_SOCK -A); s dev@zone 'echo "${SSH_AUTH_SOCK-none}"' 2>&1; kill "$SSH_AGENT_PID")" none
  # as VS Code: a server that outlives its connection, reached by the next one
  s dev@zone "cd /tmp; /opt/sekimore/libexec/busybox nc -ll -p 7391 -e /opt/sekimore/libexec/busybox echo from-server >/dev/null 2>&1 </dev/null &" 2>/dev/null
  s -N -L "127.0.0.1:45872:127.0.0.1:7391" dev@zone 2>/dev/null & local p=$!
  for _ in $(seq 40); do o=$(timeout 2 bash -c 'cat < /dev/tcp/127.0.0.1/45872' 2>/dev/null); [ -z "$o" ] || break; sleep 0.25; done
  kill $p; wait $p 2>/dev/null
  ck "a server by -L of the next connection" "$o" from-server
  if [ "$word" = none ]; then ck "nothing on stderr" "$(sort -u "$t/err")" ''
  else ck "stderr says it" "$(sort -u "$t/err" | grep -c "$word")" 1; fi
  docker rm -fv "$id" >/dev/null; docker rmi "$id-img" >/dev/null
}
L=(-v "$layer:/opt/sekimore:ro")

try "Debian 12, a user with a locked password and a group" 1000:1000 "1000:1000:1000,3000 vscode /home/vscode /bin/bash" none "${L[@]}" <<'E'
FROM debian:12
RUN groupadd -g 3000 extra && useradd -m -u 1000 -s /bin/bash -G extra vscode && passwd -l vscode \
  && printf '#!/bin/sh\nexit 0\n' > /usr/bin/xauth && chmod 0755 /usr/bin/xauth
E
try "Ubuntu 22.04, no group in SEKIVM_USER, a login shell of nologin" 1500 "1500:1500:1500 svc /srv/svc /bin/sh" none "${L[@]}" <<'E'
FROM ubuntu:22.04
RUN useradd -m -d /srv/svc -u 1500 -s /usr/sbin/nologin svc
E
try "Fedora, a home it cannot write" 1000:1000 "1000:1000:1000 u /srv /bin/bash" 'cannot write to its home /srv' "${L[@]}" <<'E'
FROM fedora:41
RUN echo 'u:x:1000:1000::/srv:/bin/bash' >> /etc/passwd
E
try "Alpine" 1000:1000 "1000:1000:1000 u /home/u /bin/sh" 'no glibc' "${L[@]}" <<'E'
FROM alpine:3.20
RUN adduser -D -u 1000 u
E
try "Debian 12 as root" 0:0 "0:0:0 root /root /bin/bash" none "${L[@]}" <<'E'
FROM debian:12
E
try "a uid that the image does not know" 1234:0 "1234:0:0 1234 / /bin/sh" 'cannot write to its home /' "${L[@]}" <<'E'
FROM debian:12
E
try "no passwd, no shell, nothing" 1234:1234 "1234:1234:1234 1234 / /opt/sekimore/libexec/shell/sh" 'no glibc' "${L[@]}" --tmpfs /tmp:mode=1777 <<'E'
FROM scratch
ENV X=1
E
# nothing said: busybox's test looks at the rights alone. VS Code's own error names the read-only file system
try "a root that is read-only" 1000:1000 "1000:1000:1000 node /home/node /bin/bash" none "${L[@]}" --read-only --tmpfs /tmp:mode=1777 <<'E'
FROM node:22-bookworm-slim
# init cannot make it in a root that is read-only
RUN ln -s /opt/sekimore/profile.sh /etc/profile.d/zz-sekimore.sh
E
exit $bad
