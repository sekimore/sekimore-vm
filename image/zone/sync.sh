#!/bin/bash
# The guest's half of the folder sync (crates/sync), built here from its source with Debian's cargo,
# as the gw image does with sekimore-gw. Run by provision.sh while the VM still has its NAT NIC, with
# the source next to it in sync/: the repository's Cargo.toml, Cargo.lock and crates/sync.
#   sync.sh            /usr/local/lib/sekivm/sekimore-sync-agent; the guest agent starts it
# rustc is there already and goes later (provision.sh); cargo goes at the end of this.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
b=$(mktemp -d /var/tmp/sekivm-sync.XXXXXX)
t0=$(date +%s)
DEBIAN_FRONTEND=noninteractive apt-get -q install -y --no-install-recommends cargo
cp -r "$here/sync/." "$b"
cd "$b"
# the other crates are not here
sed -i 's|^members = .*|members = ["crates/sync"]|; /^sekimore-vm-.* = { path = /d' Cargo.toml
cp Cargo.lock lock.ours
# Not --locked: cargo takes the other crates' packages out of the list. What is left has to be ours.
CARGO_HOME=$b/cargo cargo fetch
bash "$here/lock-subset.sh" lock.ours Cargo.lock
# static: its unit shows it no file of the VM but itself. With --target, or it holds for build scripts too
t=$(rustc -vV | sed -n 's/^host: //p')
CARGO_HOME=$b/cargo RUSTFLAGS='-C target-feature=+crt-static' \
  cargo build --release --locked --offline --target "$t" -p sekimore-vm-sync --bin sekimore-sync-agent
install -D -m 0755 "target/$t/release/sekimore-sync-agent" /usr/local/lib/sekivm/sekimore-sync-agent
used=$(du -sm "$b" | cut -f1)
cd /
rm -r "${b:?}"
DEBIAN_FRONTEND=noninteractive apt-get -q purge -y --autoremove cargo
apt-get -q clean
echo "sync: built in $(($(date +%s) - t0))s, $used MB while it was"
