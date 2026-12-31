#!/bin/bash
# Tools for work in sandbox, by its root: Debian packages, uv, node, Rust, Claude Code (not signed in).
set -euo pipefail
export DEBIAN_FRONTEND=noninteractive
t=$(mktemp -d); trap 'rm -rf "${t:?}"' EXIT
a=$(uname -m)
echo "== packages"
apt-get -qq update
apt-get -qq install -y --no-install-recommends git zsh build-essential pkg-config curl ca-certificates xz-utils jq > "$t/apt" 2>&1 || { tail -n 20 "$t/apt" >&2; exit 1; }
echo "== uv"
curl -fsSL "https://github.com/astral-sh/uv/releases/latest/download/uv-$a-unknown-linux-gnu.tar.gz" | tar -xz -C "$t"
install -m 755 "$t/uv-$a-unknown-linux-gnu/uv" /usr/local/bin/
echo "== node"
n=$(curl -fsSL https://nodejs.org/dist/latest-v24.x/SHASUMS256.txt | awk -v a="linux-${a/aarch64/arm64}.tar.xz" 'index($2, a) { print $2; exit }')
curl -fsSL "https://nodejs.org/dist/latest-v24.x/$n" | tar -xJ -C /usr/local --strip-components=1
echo "== rust"
curl -fsSL -o "$t/rustup-init" "https://static.rust-lang.org/rustup/dist/$a-unknown-linux-gnu/rustup-init"
chmod 755 "$t/rustup-init"
RUSTUP_HOME=/opt/rustup CARGO_HOME=/opt/cargo "$t/rustup-init" -q -y --no-modify-path --profile minimal > "$t/rust" 2>&1 || { cat "$t/rust" >&2; exit 1; }
printf 'export RUSTUP_HOME=/opt/rustup CARGO_HOME=/work/.cache/cargo PATH=/opt/cargo/bin:$HOME/.local/bin:$PATH\n' > /etc/profile.d/walk.sh
# zsh reads no /etc/profile
echo '. /etc/profile.d/walk.sh' >> /etc/zsh/zshenv
usermod -s /bin/zsh dev; runuser -u dev -- touch /home/dev/.zshrc
echo "== Claude Code"
curl -fsSL -o /tmp/claude-install.sh https://claude.ai/install.sh
runuser -u dev -- env HOME=/home/dev bash /tmp/claude-install.sh stable
echo "== versions"
runuser -u dev -- bash -lc 'uv --version; node --version; rustc --version; echo "claude $(claude --version)"; echo "docker $(docker version --format "{{.Server.Version}}")"'
echo "all there"
