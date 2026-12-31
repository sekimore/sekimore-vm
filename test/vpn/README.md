# test/vpn: which way the VMs' traffic takes on a Mac with a VPN (Issue #175)

By hand, on a Mac with a VPN, with the VMs up. No root, about ten minutes:

```
python3 test/vpn/way_out.py
```

It asks you to switch the VPN off, on, to let the Mac sleep, and to switch it off again. What it needs from
the environment is `sekimore-vm up`'s: `SEKIMORE_VM_HOME`, if you set it there.

More to look at, each as often as you like:

- `--host NAME[:PORT]`: connect here too. One host that only the VPN reaches, and one that must not go through it.
- `--name NAME`: compare the addresses of this name. One that only the VPN's resolver knows.
- `--sekimore-vm PATH`: when it is not in your `PATH`.
- `--once`: one look, nothing to switch.

**What to pass on**: the block at the end. It has no address and no name in it; `--host` and `--name` are
there by their number.

| Line | What it says |
|---|---|
| `to the internet`, `to --host 1` | the kind of interface by which a connection of the gw VM leaves, and whether that is this Mac's own way to the same address |
| `a public name`, `--name 1` | whether the gw VM gets an address that this Mac gets |
| `large download` | one large file without a stop: a packet size that does not fit the tunnel shows here |
| `sandbox` | the whole way from the sandbox container; needs rules that allow github.com |
| `the download from before the switch` | what became of a connection that was open when the VPN was switched. It goes on past the VPN when the line has all three: `STILL GETS DATA`, `it began by the network`, and `this Mac's way to that host is now a tunnel (VPN)`. Without the third, the VPN does not take that host, and it is right that it goes on |

`NOT KNOWN`: a tool gave no answer, or not a clear one. It says nothing about the VPN.

What it cannot see: a VPN or a filter that takes the traffic without an interface of its own; whether the
VPN's other end lets it through; UDP, which the zones do not have.

`accept-gw.sh` uses the same program for its row `gw.way-out`. `test_way_out.py` tests it with stand-ins.
