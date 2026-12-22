#!/bin/bash
# sekimore-role.service: what makes this zone VM ready. gw: the gateway containers (gw-setup.sh,
# with the image already in docker's store); app: dockerd answers (app-ready.sh).
# shellcheck source=/dev/null
. /run/sekimore/config/vm.env
case $SEKIMORE_ROLE in
  gw)
    # the WAN's DNS server from networkd's DHCP lease (there is no resolver daemon in the image)
    d=
    if [ -z "${SEKIMORE_DNS:-}" ]; then
      for _ in $(seq 100); do
        d=$(sed -n 's/^DNS=//p' /run/systemd/netif/leases/* 2>/dev/null | head -n 1 | cut -d' ' -f1)
        [ -n "$d" ] && break
        sleep 0.1
      done
      [ -n "$d" ] && echo "nameserver $d" > /etc/resolv.conf
    fi
    SPIKE_TUNED=1 exec bash /opt/spike/gw-setup.sh ;;
  app) exec bash /usr/lib/sekimore/app-ready.sh ;;
  *) echo "SPIKE role.failed unknown role $SEKIMORE_ROLE" > /dev/hvc0; exit 1 ;;
esac
