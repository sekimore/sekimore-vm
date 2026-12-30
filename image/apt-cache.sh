# shellcheck shell=bash
# Sourced by the image scripts: apt through the host's package cache (spike/win-cable/aptcache.go)
# while the image is built. Only when the host offers one: it writes the vsock port to
# /opt/sekivm/image/apt-cache.port. Without it, and in every release build, apt goes to Debian itself.
#
# The cache is a proxy that keeps packages, never the indexes. apt fetches through it as from any
# mirror: it checks the indexes' signatures and each package's hash. (Not by filling
# /var/cache/apt/archives: apt takes what lies there by its size alone.)
APT_CACHE_KEPT=/run/sekivm-apt-sources

# apt_cache_on: nothing when there is no cache
apt_cache_on() {
  local port f
  [ -f /opt/sekivm/image/apt-cache.port ] || return 0
  port=$(cat /opt/sekivm/image/apt-cache.port)
  case $port in ''|*[!0-9]*) return 0 ;; esac
  systemd-run --quiet --collect --unit=sekivm-apt-cache \
    socat TCP-LISTEN:3142,bind=127.0.0.1,reuseaddr,fork "VSOCK-CONNECT:2:$port" || return 0
  for _ in $(seq 50); do socat -u /dev/null TCP:127.0.0.1:3142 2>/dev/null && break; sleep 0.1; done
  # a proxy cannot keep what passes it over TLS; the cache itself asks Debian over HTTPS
  rm -rf "$APT_CACHE_KEPT"; mkdir -p "$APT_CACHE_KEPT"
  # shellcheck disable=SC2013 # names without spaces
  for f in $(grep -rlsE 'https://(deb|security)\.debian\.org/' /etc/apt/mirrors /etc/apt/sources.list /etc/apt/sources.list.d); do
    cp -a --parents "$f" "$APT_CACHE_KEPT/"
    sed -i -E 's,https://(deb|security)\.debian\.org/,http://\1.debian.org/,' "$f"
  done
  export http_proxy=http://127.0.0.1:3142
  echo "apt-cache: on (vsock $port)"
}

# apt_cache_off: the VM's own sources again. Fails when the cache was not on (nothing to try again without)
apt_cache_off() {
  [ -n "${http_proxy:-}" ] || return 1
  unset http_proxy
  systemctl stop sekivm-apt-cache.service
  [ ! -d "$APT_CACHE_KEPT/etc" ] || cp -a "$APT_CACHE_KEPT/etc/." /etc/
  rm -rf "$APT_CACHE_KEPT"
  echo "apt-cache: off"
}
