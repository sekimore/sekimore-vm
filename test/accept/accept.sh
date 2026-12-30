#!/usr/bin/env bash
# probe (temporary)
set -u
here=$(cd "$(dirname "$0")" && pwd)
d=$here/results/$(date +%Y%m%d-%H%M%S); mkdir -p "$d"
m() { sed -e "s|$HOME|<home>|g" -e "s|$(hostname -s)|<host>|g"; }
{
  echo "# probe"; echo; echo "| Step | Result | Detail |"; echo "|---|---|---|"
  for t in cargo rustc rustup go python3 vfkit gvproxy curl xz shasum hdiutil iperf3 brew; do
    echo "| tool.$t | INFO | $(command -v $t 2>&1 | m) $($t --version 2>&1 | head -1 | m | tr '|' '/') |"
  done
  echo "| vfkit.brew | INFO | $(ls -la /opt/homebrew/bin/vfkit 2>&1 | m | tr '|' '/'); $(/opt/homebrew/bin/vfkit --version 2>&1 | head -1); sha $(shasum -a 256 /opt/homebrew/bin/vfkit 2>&1 | cut -c1-64) |"
  echo "| host | INFO | $(sw_vers -productVersion) $(uname -m) $(sysctl -n machdep.cpu.brand_string) $(( $(sysctl -n hw.memsize) / 1073741824 ))G; free $(df -h "$HOME" | tail -1 | awk '{print $4}'); user $(id -un | m) admin? $(id -Gn | tr ' ' '\n' | grep -cx admin) |"
  echo "| gvp | INFO | $(ls /opt/homebrew/opt/podman/libexec/podman/gvproxy 2>&1 | m); $(ls -d "$HOME"/sekimore* "$HOME"/.local/state/* 2>&1 | m | tr '\n' ' ') |"
  echo "| home | INFO | $(ls "$HOME" 2>&1 | m | tr '\n' ' ') |"
  echo "| cargohome | INFO | $(ls "$HOME/.cargo/bin" "$HOME/.rustup/toolchains" 2>&1 | m | tr '\n' ' ') |"
} > "$d/summary.md"
cat "$d/summary.md"
