# spike/wiring: one gateway per wire, in containers

Emulates the VM wiring on a Linux docker host: no VMs, same gateway code.

- One unchanged sekimore-gw gateway container per wire (project). No docker.sock, no `pid: host`,
  no `--privileged`: `NET_ADMIN`, `NET_RAW` and `net.ipv4.ip_forward=1` only.
- The app is wired by a veth whose gateway end is moved into the gateway's netns as `lan0`
  (`10.100.N.1/24`, app `10.100.N.2`). The entrypoint waits for `lan0` before it starts.
- The config is approved into the gateway's DB first (`sekimore-relay config-approvals add`);
  the gateway runs only an approved config. `network.host_enforcement: false`, `lan_subnets` set.

Run (needs docker and `ghcr.io/amakata/sekimore-gw:0.3.2-beta.15`):

```
bash harness.sh          # 16 PASS expected, then cleans up
KEEP=1 bash harness.sh   # keep the containers
bash harness.sh clean
```

`wiring-test.sh` runs inside an app (container or VM) and prints one `PASS` / `FAIL` / `INFO`
line per check. Env: `GW`, `OTHER_APP`, `OTHER_GW` (space-separated lists; rows get `@<ip>`), `HOST`,
`ALLOWED`, `DENIED`; `PROXY=1` adds the Squid checks (Squid is off unless configured).

Known: the gateway's Web UI (8080) answers on every interface, so the app reaches it (`INFO gw.webui`).
