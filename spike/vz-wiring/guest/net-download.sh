#!/bin/sh
# For run.sh's throughput rows (ssh spike-gw / spike-app-a sudo sh /opt/spike/net-download.sh ...):
#   net-download.sh vm|dev|nested <url>
# Downloads <url> once from this VM, from dev, or from a container nested in dev, and prints
# "<bytes per second> <bytes>". Bounded in time; exit non-zero on failure.
url=$2
case $1 in
  vm)
    exec timeout 130 curl -fsS -o /dev/null --max-time 120 -w '%{speed_download} %{size_download}\n' "$url" ;;
  dev)
    exec timeout 130 docker exec dev curl -fsS -o /dev/null --max-time 120 -w '%{speed_download} %{size_download}\n' "$url" ;;
  nested)
    # busybox wget reports no speed: time it with the VM's /proc/uptime (not namespaced)
    # shellcheck disable=SC2016 # expanded by the nested sh
    exec timeout 150 docker exec dev docker run --rm -e "URL=$url" alpine sh -c '
      set -o pipefail
      s=$(cut -d" " -f1 /proc/uptime)
      b=$(wget -q -T 30 -O - "$URL" | wc -c) || exit 1
      e=$(cut -d" " -f1 /proc/uptime)
      awk -v b="$b" -v s="$s" -v e="$e" "BEGIN { if (b > 0 && e > s) printf \"%f %d\\n\", b / (e - s), b; else exit 1 }"' ;;
  *)
    echo "usage: $0 vm|dev|nested <url>" >&2; exit 2 ;;
esac
