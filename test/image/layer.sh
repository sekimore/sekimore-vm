#!/bin/bash
# The app layer (image/zone/layer.sh) on images of other Linuxes, without a zone VM: makes the layer in
# a Debian container, then runs each image with it. Needs docker; run by hand.
#   layer.sh [--platform linux/amd64] [<image>=<uid[:gid]> ...]
# It shows that the programs work there. The containers are privileged, so it says nothing about the
# confinement in the zone VM, where Incus runs them unprivileged.
set -u
here=$(cd "$(dirname "$0")/../.." && pwd)
plat=(); [ "${1:-}" != --platform ] || { plat=(--platform "$2"); shift 2; }
[ $# -gt 0 ] || set -- ubuntu:22.04=1000:1000 debian:12=0:0 alpine:3.20=1000 fedora:41=1000 node:22-bookworm-slim=1000 busybox:latest=0
id=sekivm-layer-$$ bad=0
trap 'docker rm -fv "$id" "$id-make" >/dev/null 2>&1; docker volume rm "$id" "$id-gw" >/dev/null 2>&1' EXIT

# bash as sh: apt gives mmdebstrap's shell a descriptor above 9 in an emulated container, which dash
# does not take
docker run --rm --privileged --name "$id-make" "${plat[@]}" -v "$here/image/zone:/src:ro" -v "$id:/out" -v "$id-gw:/gw" debian:trixie sh -ec '
  apt-get -q update >/dev/null; DEBIAN_FRONTEND=noninteractive apt-get -q install -y --no-install-recommends mmdebstrap patchelf gcc libc6-dev curl ca-certificates openssl >/dev/null 2>&1
  ln -sf bash /bin/sh
  bash /src/layer.sh /src/layer /opt/sekimore; cp -a /opt/sekimore/. /out/; cat /out/VERSIONS
  # a gateway certificate for the last rows: trusted by nobody, it changes nothing but the files
  openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -keyout /dev/null -out /gw/ca.crt -days 2 -subj /CN=sekivm-test-gateway 2>/dev/null' || exit 1

ck() { if [ "$2" = "$3" ]; then echo "  ok   $1"; else echo "  FAIL $1: '$2' (want '$3')"; bad=1; fi; }
# LD_LIBRARY_PATH: an image's ENV must not lead the layer to the image's libraries
start() {
  docker run -d --privileged --name "$id" "${plat[@]}" -e "SEKIVM_USER=$user" -e LD_LIBRARY_PATH=/usr/lib:/lib -v "$id:/opt/sekimore:ro" -v /var/lib/docker \
    --stop-signal PWR --entrypoint /opt/sekimore/init "$image" >/dev/null
}
r() { docker exec "$id" /opt/sekimore/libexec/busybox "$@" 2>&1; }
d() { docker exec -u "$user" -e HOME=/tmp "$id" docker "$@" 2>&1; }
up() { for _ in $(seq 60); do d info >/dev/null && { echo up; return; }; sleep 1; done; docker logs "$id" 2>&1 | tail -n 3; }
# the list of authorities that the layer gives buildx and Compose, as Compose hands it on: null for none
told() { docker exec -u "$user" -e HOME=/tmp "$@" "$id" docker compose -f /tmp/b/env.yaml config 2>&1 | sed -n 's/^ *SSL_CERT_FILE: //p'; }
for a in "$@"; do
  image=${a%=*} user=${a##*=}
  echo "$image, user $user"
  start || { bad=1; continue; }
  ck "dockerd answers the user" "$(up)" up
  ck "a nested container with --init has the network" "$(d run --rm --init alpine:3.20 sh -c 'wget -qO /dev/null http://deb.debian.org/ && echo yes' | tail -n 1)" yes
  d run -d --name web -p 8099:80 alpine:3.20 sh -c 'while :; do printf "HTTP/1.0 200 OK\r\n\r\nhi" | nc -l -p 80; done' >/dev/null
  sleep 1
  ck "a published port" "$(r wget -qO- -T 5 http://127.0.0.1:8099/)" hi
  ck "docker exec" "$(d exec web echo ok)" ok
  # shellcheck disable=SC2016 # for the shell in the container
  docker exec -i -u "$user" -e HOME=/tmp "$id" /opt/sekimore/libexec/busybox sh -c 'mkdir -p /tmp/b && cat > /tmp/b/Dockerfile && printf "services:\n  s:\n    build: /tmp/b\n" > /tmp/b/compose.yaml
    printf "services:\n  e:\n    image: x\n    environment: [SSL_CERT_FILE]\n" > /tmp/b/env.yaml' <<'E'
FROM alpine:3.20
RUN --mount=type=cache,target=/c echo built > /x
CMD cat /x
E
  ck "a build with buildx" "$(d build -q -t t /tmp/b >/dev/null; d run --rm t)" built
  ck "compose" "$(d compose -f /tmp/b/compose.yaml run --rm s | tail -n 1)" built
  # --pull: buildx asks Docker Hub for a token, by the image's authorities or, where it has none, the layer's
  ck "a build asks the registry itself" "$(d build --pull -q -t p /tmp/b 2>&1 | grep -c '^sha256:')" 1
  ck "and compose" "$(d compose -f /tmp/b/compose.yaml build --pull -q >/dev/null 2>&1; echo $?)" 0
  # of the default images, these two have authorities of their own
  case $image in alpine:*|fedora:*) own=null ;; *) own=/run/sekimore/ca.crt ;; esac
  ck "the layer's authorities only where the image has none" "$(told)" $own
  ck "the user's SSL_CERT_FILE comes first" "$(told -e SSL_CERT_FILE=/tmp/mine)" /tmp/mine
  ck "compose is the pinned one" "$(d compose version --short)" "$(r awk '$1 == "docker-compose" { print $2 }' /opt/sekimore/VERSIONS)"
  ck "and buildx" "$(d buildx version | cut -d' ' -f2)" "v$(r awk '$1 == "docker-buildx" { print $2 }' /opt/sekimore/VERSIONS)"
  # shellcheck disable=SC2016 # for the shell in the container
  r sh -c 'kill -9 $(cat /run/docker.pid)' >/dev/null; sleep 5
  ck "dockerd again after it was killed" "$(up)" up
  ck "and the console says so" "$(docker logs "$id" 2>&1 | grep -c 'dockerd ended')" 1
  t=$(date +%s); docker stop -t 60 "$id" >/dev/null
  ck "SIGPWR ends it" "$(docker inspect -f '{{.State.ExitCode}}' "$id") $([ $(($(date +%s) - t)) -lt 50 ] && echo soon)" "0 soon"
  docker start "$id" >/dev/null
  ck "started again" "$(up)" up
  if [ $own != null ]; then
    # files where Go looks that give it no authority: the first one it can read, empty, ends its search
    b=/opt/sekimore/libexec/busybox
    r sh -c "$b mkdir -p /etc/ssl/certs && : > /etc/ssl/certs/ca-certificates.crt && $b cp /run/sekimore/ca.crt /etc/ssl/cert.pem"
    ck "an empty first file is no list" "$(told)" /run/sekimore/ca.crt
    r sh -c "echo none > /etc/ssl/certs/ca-certificates.crt; $b rm /etc/ssl/cert.pem"
    ck "nor one without a certificate" "$(told)" /run/sekimore/ca.crt
    r cp /run/sekimore/ca.crt /etc/ssl/certs/ca-certificates.crt
    ck "a list the image has got is its own" "$(told)" null
    ck "and a build takes it" "$(d build --pull -q -t p /tmp/b 2>&1 | grep -c '^sha256:')" 1
  fi
  docker rm -fv "$id" >/dev/null
done

# with the zone gateway's certificate: ca.sh writes it, with Debian's authorities, into an image without any,
# which is then its own list
docker run --rm -v "$id:/out" -v "$id-gw:/gw:ro" debian:trixie cp /gw/ca.crt /out/gateway/ca.crt || exit 1
image=busybox:latest user=0
echo "$image, user $user, with a gateway certificate"
start || exit 1
ck "dockerd answers the user" "$(up)" up
docker exec -i "$id" /opt/sekimore/libexec/busybox sh -c 'mkdir -p /tmp/b && cat > /tmp/b/Dockerfile && printf "services:\n  e:\n    image: x\n    environment: [SSL_CERT_FILE]\n" > /tmp/b/env.yaml' <<'E'
FROM alpine:3.20
CMD true
E
# shellcheck disable=SC2016 # for the shell in the container
ck "the image's list has the gateway's certificate" "$(r sh -c 'b=/opt/sekimore/libexec/busybox; $b grep -qF "$($b sed -n 2p /opt/sekimore/gateway/ca.crt)" /etc/ssl/certs/ca-certificates.crt && echo yes')" yes
ck "so the layer's is not needed" "$(told)" null
ck "and a build asks the registry" "$(d build --pull -q -t p /tmp/b 2>&1 | grep -c '^sha256:')" 1
docker rm -fv "$id" >/dev/null
exit $bad
