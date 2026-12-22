#!/bin/sh
# The guest agent (Issue #24's contract): one request per connection on vsock 1024 (socat).
#   ping   -> pong
#   ready  -> "ready <uptime when the role became ready>" or "starting <uptime now>"
#   uptime -> <seconds since the kernel started>
up() { cut -d' ' -f1 /proc/uptime; }
read -r cmd || exit 0
case $cmd in
  ping) echo pong ;;
  ready) if [ -f /run/sekimore/ready ]; then echo "ready $(cat /run/sekimore/ready)"; else echo "starting $(up)"; fi ;;
  uptime) up ;;
  *) echo "error unknown request" ;;
esac
