#!/bin/sh
# For run.sh's throughput rows (ssh spike-gw / spike-app-a sudo sh /opt/spike/net-download.sh ...):
#   net-download.sh vm|dev|nested <url>
# Downloads <url> once from this VM, from dev, or from a container nested in dev, and prints
# "<bytes per second> <bytes>", plus " cut" when curl stopped at its 120s limit (a slow link
# still gets a number). Bounded in time; exit non-zero on failure.
url=$2
# curl_dl <command prefix...>: curl run by that prefix; exit 28 (time limit) counts as measured
curl_dl() {
  out=$(timeout 130 "$@" curl -fsS -o /dev/null --max-time 120 -w '%{speed_download} %{size_download}' "$url")
  rc=$?
  case $rc in
    0) echo "$out" ;;
    28) echo "$out cut" ;;
    *) echo "curl exit $rc"; return "$rc" ;;
  esac
}
case $1 in
  vm)
    curl_dl env ;;
  dev)
    curl_dl docker exec dev ;;
  nested)
    # busybox wget reports no speed: time it with the VM's /proc/uptime (not namespaced)
    # shellcheck disable=SC2016 # expanded by the nested sh
    exec timeout 150 docker exec dev docker run --rm -e "URL=$url" alpine sh -c '
      set -o pipefail
      s=$(cut -d" " -f1 /proc/uptime)
      b=$(timeout 140 wget -q -T 30 -O - "$URL" | wc -c) || exit 1
      e=$(cut -d" " -f1 /proc/uptime)
      awk -v b="$b" -v s="$s" -v e="$e" "BEGIN { if (b > 0 && e > s) printf \"%f %d\\n\", b / (e - s), b; else exit 1 }"' ;;
  *)
    echo "usage: $0 vm|dev|nested <url>" >&2; exit 2 ;;
esac
