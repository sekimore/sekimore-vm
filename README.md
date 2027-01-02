# sekimore-vm

Running the [sekimore-gw](https://github.com/Amakata/sekimore-gw) gateway and the dev
environments it guards in lightweight VMs instead of containers.

Work in progress.

## Layout

| Path | What |
|---|---|
| `crates/cli` | `sekimore-vm`: the CLI and the daemon (`sekimore-vm daemon`), one binary |
| `crates/service` | the daemon: owns the VMs and the relays, REST API on a per-user AF_UNIX socket |
| `crates/api` | REST types (serde), shared with other clients |
| `crates/approve` | the person's approval of a project's rules: key, approved copies, review. The CLI links it, the daemon does not; an orchestrator takes it over |
| `crates/vmm` | the VMM trait, the OpenVMM adapter (Windows), a stub elsewhere, the pin check |
| `crates/proto` | wire formats: the cable's frames, the control channel, sessions in the containers |
| `crates/guest-agent` | in the zone VM: runs `exec` and `shell` in the containers; in the gw VM: takes the stream of signatures. Built there with Debian's `rustc` |
| `crates/sync` | two-way sync of a host folder with a folder in the VM: the host's half and the guest's (`sekimore-sync-agent`), over any byte stream. The daemon runs the first while the zone VM is up |
| `third_party/openvmm` | the pinned OpenVMM fork build (commit and sha256) |
| `third_party/sekimore-gw` | the pinned sekimore-gw source the gw VM image is built from |
| `image/` | the guest images' second provisioning stage: `gw` (sekimore-gw as a .deb and systemd service, no Docker), `zone` |
| `test/accept` | acceptance on a real machine ([README](test/accept/README.md)) |
| `test/vpn` | on a Mac with a VPN: which way the zones' traffic takes ([README](test/vpn/README.md)) |
| `test/walk` | a person's first day with the zones, command by command (macOS) |
| `spike/` | frozen evidence; its Go code is the specification the crates port |

```
sekimore-vm up        # start the daemon if needed, boot the gw VM and the zone VM, link wires a and b
sekimore-vm up --gateway    # macOS: the gw VM alone, no zone VM: approve before any project code runs; up starts the rest
sekimore-vm status    # one line per VM and per wire (-v for details, --json)
sekimore-vm down      # power off, stop the relays, remove the sockets; disks stay
sekimore-vm restart gw    # boot the gw VM again; the zone VM and the wires stay up
sekimore-vm suspend   # macOS: save the zone VM to the disk, power the gw VM off; the next up resumes the zone (--fresh boots it)
                      #   needs you logged in at the Mac with the login keychain unlocked (as far as is known)
sekimore-vm ls        # the zone VMs: zone (the default one) and those created by name
sekimore-vm create shop --memory 8G --cpus 4    # record a zone VM; it does not start yet (Issue #101)
sekimore-vm rename shop store    # another name for one that does not run; its disk stays
sekimore-vm up shop     # start one beside the others (macOS); the gw VM starts with the first
sekimore-vm down shop   # stop it alone; the gw VM stops with the last
sekimore-vm destroy shop    # delete one that does not run, and its disk; asks you to type the name (--yes)
sekimore-vm clone https://git.example/org/shop shop --to ~/sekimore/shop    # the first repository, fetched in trusted; then synced
sekimore-vm approve <project> --file <folder>/.sekimore/config.yml    # what the project's rules would change; in force after a yes
sekimore-vm approve <project> --withdraw    # close both zones
sekimore-vm approve --history <project>    # what each approved version opened and closed, newest first
sekimore-vm login github    # sign in to a forge, for the zones' requests; logout github forgets the token
sekimore-vm credentials set anthropic    # the value of a model provider's credential the rules name: typed or on stdin
sekimore-vm gw-config     # print the gw VM's gateway.yml: one sekimore-gw tenant per wire
sekimore-vm shell sandbox            # a login shell in a container of the zone VM: sandbox or trusted
sekimore-vm exec sandbox -- git log  # one command there, with its stdin, stdout, stderr and exit code
sekimore-vm build sandbox            # a new sandbox from .sekimore/Dockerfile of this folder
sekimore-vm build trusted            # a new trusted from the approved .sekimore/trusted.Dockerfile
sekimore-vm config vm.memory 12G   # the host config: set a key; without a value read it, --unset, --list
sekimore-vm config shop.folders.work ~/src/shop    # sync this folder with the zones' /work; --unset ends it
sekimore-vm config shop.folders.work ~/src/shop --vm /work/workspace/shop    # with this folder in it
sekimore-vm sync shop       # the answer to a paused folder: go on
sekimore-vm restore shop    # or put the files back
```

`exec` and `shell` run as `dev` in `/work`; `--root` makes it the container's root. Nothing of the host's
environment goes in except the terminal's kind.

## The host config

Your settings for this computer: the sizes, the ceiling, a folder to sync, the signing key, the proxy.
They are in `state.sqlite3` of sekimore-vm's state folder, and only `config` (or the daemon's API)
changes them. `up` puts a change in force.

```
sekimore-vm config --list                       # every key, what is set and the defaults (--json)
sekimore-vm config vm.memory 12G                # set
sekimore-vm config vm.memory                    # read
sekimore-vm config vm.memory --unset            # the default again
sekimore-vm config ceiling.deny_domains '["gist.example"]'      # a list, as in TOML
sekimore-vm config 'forges."ghes.example".oauth_client_id' ...  # a name with a dot is quoted
sekimore-vm config --log                        # when each key changed; never a value
```

- Each key has a kind (text, true or false, a number, a size such as `8G`, a list) and is checked when
  it is written, also against the others: `proxy.ca` needs a `proxy.url` at `https://`. An unknown key is
  refused with its name. Nothing is changed by a command that is refused.
- Only `config` sets the host config; it is kept in `state.sqlite3`. A `config.toml` left from an earlier version is not read and not deleted.
- A folder to sync that holds sekimore-vm's state, the approvals, the disks, your home or the settings of
  programs is refused when it is set, by any key.

- What a container writes on your terminal is cleaned: no clipboard, no window title, no links.
  `exec` on a terminal keeps text and colours only.
- `exec --raw`, a pipe and a file get the exact bytes. So does what comes after the pipe:
  `exec ... | less -R`, and `exec` over an `ssh` without a terminal, put them on your terminal
  uncleaned.
- A container can make its prompt look like your own. `shell` says on a line of its own which zone it
  enters, and when it ended.
- `exec` gives the command no terminal, so a shell shows no prompt there. Programs that draw on the
  screen (`claude`, `vim`, `top`) need `shell`: start them in it.
- `exec` exits with the command's code; 125 is sekimore-vm's own failure.
- `build` sends the Dockerfile alone, so COPY and ADD of local files fail. It is built in sandbox, with sandbox's
  network and limits. Ctrl-C cancels it.
  - The sandbox in use stays as it is, also when the build fails. The new one is taken at the next `down` and `up`:
    `/home`, `/work` and docker's images are kept, other changes in the old one are not.
  - `exec` and `shell` run as the image's USER there. ENTRYPOINT and CMD do not run.
  - `--file <Dockerfile>`, `--build-arg NAME=value`; `--log` shows the output of the last build again.
  - The file is read only when it is a regular file: a link is not followed, nor is `.sekimore` a link.
- The gateway may name variables for all programs of a zone. `exec`, `shell` and SSH set them when they start; a
  value of your own that is set later, in a profile or a shell, stays.
- A command ends with its client: close the window and it is gone. What detached itself (`nohup`,
  `docker run`) goes on until `down`.
- `down` gives each container 25 s for a clean stop, then kills it: what was not written by then can be
  lost. Docker's own limit is 10 s per container. A database that needs longer wants
  `docker run --stop-timeout 20`, not much more.

## A folder of the host in `/work`

```
sekimore-vm config shop.folders.work ~/src/shop --vm /work/workspace/shop   # the zone's folder; without --vm all of /work
sekimore-vm config projects.shop.folders.work.options.exclude '["logs", "tmp"]'   # left out besides the names below
sekimore-vm config projects.shop.folders.work.options.history 5G   # of replaced and removed files; the default
```

- Changes go both ways while the zone VM is up. `status` shows the state, `status -v` what is left out
  and why.
- One folder. A second one is refused.
- The zone's folder has to be there: it is not made, and `status` says so. Nothing beside it is synced. No
  part of its path may be a link; if the zone moves or replaces it, the sync stops until it is back.
- Changed on both sides: the zone's version keeps the name, yours stays next to it as
  `<name>.sync-conflict-<time>-host`.
- It stops and asks before the zone deletes or replaces very much: more than 200 files in ten minutes,
  more than half of them (from 10 on), all of them, or anything after the zone's disk was made anew.
- Another folder on either side, also a new one of the host in the same place, begins like a first sync:
  what either side has goes to the other, and nothing is deleted because the first folder had it. So take
  an empty folder of the host when you name another one of the zone. An empty one in the place of one that
  had files is refused: it may be where a disk was mounted.
- What it replaces or removes on the host goes to `sync/<project>/work/history` in sekimore-vm's state
  folder: for 30 days, the last version of a file longer. When it is full, the zone's versions go
  first; before yours go, it asks.
- Not synced, at any depth:
  - `.git`, `.hg`, `.jj`
  - `node_modules`, `target`, `dist`, `.venv`, `__pycache__`, `.cache`, `.pytest_cache`, `.mypy_cache`,
    `.ruff_cache`, `.tox`, `.nox`, `.gradle`, `.next`, `.nuxt`, `.turbo`, `.parcel-cache`, `.terraform`,
    `.DS_Store`
  - what you add with `options.exclude`: whole names of files or folders, no paths and no patterns. What
    was synced before stays where it is, on both sides
  - links, special files, files over 2 GiB, names that Windows or macOS cannot hold or that hide what
    they are
- Your home folder, folders in it that begin with a dot (`~/.ssh`), and those with sekimore-vm's own
  files are refused.
- **What the zone writes there is not to be trusted.** Programs of the host act on some files by
  themselves: `.vscode/tasks.json`, `.envrc`, a `Makefile`. They are synced; look before you open or run.

### The first clone

```
sekimore-vm clone https://git.example/org/shop shop --to ~/sekimore/shop   # --json for a client, --timeout 30m the default
```

- git runs in trusted, never on the host. While it runs, the URL's host alone is open, for trusted
  alone; the ceiling still holds. Then it is closed again: also after an error, the time limit, Ctrl-C,
  and when `clone` is killed (a guard process closes it; `up` closes anything left). It approves nothing.
- Only `https://<name>/<path>` URLs, without a user or password. An ssh URL is refused with its https
  form: no key may be in a zone. Private repositories cannot be cloned yet (Issue #253).
- The clone goes to the zones' `/work/<project>`; a broken one leaves nothing. Then the folder of the host
  is made (an empty one is taken, one with anything in it refused), `<project>.folders.work` is set to
  it, and `clone` waits until it is synced. Next: `approve <project> --file <folder>/.sekimore/config.yml`.
- While another project is approved, trusted gets its approved rules back afterwards instead of being
  closed (signed again, as `up` does), in every one of those cases; the sandbox keeps its rules
  throughout. If they cannot be put back, trusted is closed and the guard keeps trying; `up` puts them
  back too. What could not be put back (a limit of the host config that is gone, no key) is refused
  before anything opens.
- Only while no folder is synced yet (Issue #254), in the default zone VM.

### The same repository on both sides

`.git` is not synced, so a git on the host knows nothing of the commits made in the zone.

**Use git in the zone only**, and a folder without `.git` on the host. It begins empty and the first sync
fills it:

```
mkdir ~/sekimore/shop
sekimore-vm config shop.folders.work ~/sekimore/shop --vm /work/workspace/shop
sekimore-vm exec sandbox -- git -C /work/workspace/shop status
```

With a checkout on the host that has to stay one:

- Before the first sync, bring both to the same commit without changes of their own. On Windows set
  `git config core.autocrlf false` in it before you check out: other line ends are other files.
- The zone's work shows as changes that are not committed, also after the zone committed it. Once that is
  pushed, bring the host's git up to date with the zone's branch. This changes no file:

  ```
  git fetch &&
  git update-ref refs/heads/<branch> origin/<branch> &&
  git symbolic-ref HEAD refs/heads/<branch> &&
  git reset &&
  git branch -u origin/<branch>
  ```

  Keep the `&&`: without a branch of that name on the remote, nothing after the second line may run.

  What was staged on the host is no longer staged; the files stay as they are. Commits of `<branch>` on
  the host that were not pushed are no longer on it. A plain `git reset origin/<branch>` would move the
  branch that is checked out on the host instead, and its next push would publish the zone's commits
  there.
- Do not `pull`, `switch`, `stash` or `reset --hard` on the host: that rewrites the files in the zone while
  it works. A switch of the branch in the zone does the same to the host's, and may ask first.
- Hooks that lie in the repository itself (`core.hooksPath`, as husky sets it) are files that the zone can
  write, and a commit on the host runs them.

## Rules

Which hosts the zones reach comes from the project's `.sekimore/config.yml`, in sekimore-gw's format:

```yaml
allow_domains: [pypi.org, .pythonhosted.org]
trusted:                      # what differs for the trusted zone
  add: [deploy.example]
  remove: [pypi.org]
```

- The file is a request. What runs in the sandbox may write it, so nothing in it counts until a
  person approves it on the host. A later edit waits for the next `approve`; `status` says so.
- `approve` shows what opens and what closes, and the file's line, and how many entries open directly
  before the question. It puts in force exactly the bytes it read.
- Rules for a forge are put together: what is equal for several repositories is there once, with all of
  them named. What can do harm (merge, delete, push to `main`, ...) comes first, each in a line of its
  own. `--all` shows every rule by itself.
- A host at a private address (your office's network, a VPN) needs its own entry, with its range:
  `allow_private: [{ host: git.corp.example, range: 10.20.0.0/16 }]`. `allow_domains` never opens one.
  `approve` shows it first, as it lets the AI in sandbox into your own network; `status` lists it,
  and says when it opens nothing as the gateway's own networks have all of the range.
  Write the range as narrow as you can: who answers for the name chooses the host in it.
  **The gateway cannot tell the address of this computer in your network**: inside the range, it is reached
  like any other host there. Leave it out of the range.
- Without a terminal it only shows, with the command that approves this version. `--id` takes the whole
  sha256; the 12 digits elsewhere are only for reading.
- `restart gw` returns when both zones can use their network again. One that cannot within 20 seconds: exit 1 and its name.
- Every start of the gateway begins closed. `up` and `restart gw` put the approved version in force
  again without a question. If the gateway's service alone crashed, `status` says so: run `up`.
- `approve --withdraw` says "closed" only when the gateway confirms it. If it does not get there, `status`
  shows what is still in force, and `up` or another `--withdraw` closes it. While nothing was ever
  approved, the image's own rules are in force; `status` says that, too.
- After a withdrawal `up` and `restart gw` end with 0: the zones stay closed until you approve something.
- One project at a time: approving another one replaces it.
- `approve --history <project>` and `status --json` (`rules.versions`) tell what each approved version
  opened and closed against the one before it, from the kept copies. What the approved version allows
  (`rules`) is worked out on this computer with your settings of now: a gateway that still has the
  settings of before, until the next `up`, may allow otherwise.
- Keys of older gateways (`domain_handlers`, `relay`, ...) are listed as not supported yet. Limits among
  them are **not enforced**.

Trusted from a Dockerfile of the project: `.sekimore/trusted.Dockerfile`, beside `config.yml`.

- It is part of the request. `approve` shows it (all of it when new, the changed lines otherwise), and
  keeps the bytes it showed with the approval. Without a terminal `--id` and `--trusted-id` name both versions.
- Every `FROM` (and `COPY --from`, `RUN --mount=from=`) names its image by digest: `name@sha256:...`.
  Nothing comes from the project's folder (no `COPY` or `ADD` of a local file), no parser directive, no
  here-document (not two `<` in one `RUN`, `COPY` or `ADD`: put those in a script). `ADD` of a URL
  needs `--checksum` (`sha256:...`; git: the commit). `approve` refuses anything else, with the line.
- `build trusted` builds the approved copy, never the file as it is now, in trusted itself: trusted's
  network, rules and limits. The new one is taken at the next `down` and `up`; `/home` and `/work` are
  kept. A build that fails, or whose Dockerfile is no longer the approved one when it ends, leaves trusted
  as it is.
- A later edit waits for the next `approve`; `status` and `status --json` say so
  (`rules.versions[].waiting.trusted_dockerfile`, warning `trusted_image`).
- At its start the zone VM holds a trusted built from a Dockerfile until `up` (or `restart`) says which
  one is approved: it starts only if that is the one, and the image's own starts in its place otherwise.
  So `approve --withdraw`, or an approval without the file or with another, is in force at the next
  `up` when the VMs are down, and at the next `down` and `up` when they run.

The containers get the files of their gateway, each only its own, read-only in `/opt/sekimore/gateway`:

- they trust the gateway's certificate, git reads the gateway's settings, and `sekimore` is a command there
- `approve`, `up` and `restart gw` bring them, also while the containers run; `approve --withdraw` takes them away
- if a container does not take them, the command says why and ends with 1. The rules are in force all
  the same; run `up` again
- with nothing approved, `up` and `restart gw` leave the containers with none of them
- a `/usr/local/bin/sekimore` of your own is kept as `sekimore.own` while the gateway's is there

> **Known risk.** The program and the settings for git come from the gw VM as they are. Somebody who takes
> over the gw VM can run commands with them in both containers, `trusted` too. The zones do not check who
> made them.

What no project may open, and your own differences, are in the host config. It needs no approval; `up`
puts a change in force. If an entry that keeps something closed is gone, `up` closes both zones and asks
you to approve again:

```
sekimore-vm config ceiling.deny_domains '["gist.example"]'
sekimore-vm config ceiling.deny_private true          # no host at a private address, whatever is approved
sekimore-vm config projects.shop.trusted.add '["status.example"]'
```

The approval key, the approved copies and their history are in `approvals/` of sekimore-vm's state folder
(`SEKIMORE_VM_APPROVALS` for another one). No VM reaches it; any program of the same user does.
Do not put it in a folder a zone can write to. On macOS and Linux a key that others can read is refused.

### With a VPN (macOS)

What the zones reach leaves the Mac as the Mac's own connections do: by the VPN when that is the Mac's way
to the host, else not. Names come from the Mac's resolver, also from one that a VPN sets for a single
domain. This follows from how it is built; `test/vpn` shows it on your Mac, and it has not been run with a
VPN yet.

- A proxy that is set on the Mac is not used.
- A host whose address is private (`10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`, `100.64.0.0/10`) stays
  closed, also behind a VPN, until you approve a rule with its name and range (`allow_private`).
  `allow_domains` does not open it.
- A connection that is open when the VPN comes on is not ended by sekimore-vm.

### SSH, for VS Code Remote-SSH

```
sekimore-vm ssh-config --sandbox      # once; without --sandbox only trusted
```

Put the `Include` line it prints first in `~/.ssh/config`, then:

```
sekimore-vm ssh-config --check
ssh sekimore-vm.sandbox               # VS Code: Remote-SSH: Connect to Host..., folder /work
```

- **VS Code in sandbox: the AI there can read and change your files and run programs on this computer.
  No setting prevents it** ([Issue #44](https://github.com/sekimore/sekimore-vm/issues/44)).
  `sekimore-vm shell sandbox` does not have this risk.
- `ssh` in a terminal shows what the zone prints as it is: it can set the clipboard, for one. `shell` and
  `exec` take that out.
- **A `Host *` of yours acts on the zones too**: a `RemoteForward` in it would let the zone reach this
  computer. `--check` and each connection ask `ssh -G`, and refuse with what is in the way. Write
  `Host * !sekimore-vm.*` for `Host *`, and `Match host !sekimore-vm.*,* ...` for a `Match` on `command`,
  `exec`, `sessiontype`, `user` or `tagged`: how those come out is only known when ssh connects.
- Further `IdentityFile` lines may stay: ssh offers the zone no key but ours, which is ECDSA P-521. A key of
  yours of that kind is refused, and one whose kind cannot be looked up: named with `%u` or `${HOME}`, or in an
  old file format without its `.pub`.
- The check cannot see: options on ssh's command line (`-R`, `-o`, `-F`); a connection that is open
  already (`-S`); another `ssh` than the one in the `PATH`; an alias of yours with
  `HostName sekimore-vm.sandbox`. `SendEnv` of `LANG`, `LC_*`, `COLORTERM` and `NO_COLOR` is let through, as
  macOS and Debian set it for every host: put no secret into a variable of such a name.
- VS Code with `remote.SSH.configFile`: `ssh-config --sandbox --file <that file>`, and the `Include` line
  goes in there.
- VS Code fetches its server and extensions from inside the zone. Either the zone's rules allow
  `update.code.visualstudio.com`, `vscode.download.prss.microsoft.com`, `.vscode-cdn.net`,
  `marketplace.visualstudio.com`, `.vscode-unpkg.net`, `.gallerycdn.vsassets.io` and
  `.gallery.vsassets.io`; or VS Code's settings have the computer fetch them:
  `"remote.SSH.localServerDownload": "always"`, `"remote.downloadExtensionsLocally": true`. Neither has been
  tried with VS Code yet.
- Windows: with the `ssh` that comes with Windows. Git's own may not find the included file.
- Nothing listens: `ssh` runs `sekimore-vm ssh-proxy`, which starts an `sshd` in the container for
  this connection. The key is for this alone, the host key is checked without a question.
- Forwarding goes from the host into the container only. No agent, no X11, no `-R`.
- A container made from a Dockerfile of yours: same host names, nothing to install in the image. You are the
  image's `USER`, with its home, shell and `ENV`. VS Code also needs glibc in the image, as Debian, Ubuntu and
  Fedora have it, and a home that the user can write to. **On Alpine `ssh` works and VS Code does not.**
  `ssh`, `shell` and `exec` have the `PATH` of the image's `ENV`, login shells too (`bash -lc`, which VS Code
  asks for the environment): the container gets a link in `/etc/profile.d` for that. That `PATH` comes before
  what files in `/etc/profile.d` add; `~/.profile` can still put something in front. `LD_PRELOAD` in the
  image's `ENV` is not set over SSH.
- After the container or the VM started again, connect again (VS Code: *Reload Window*). After a
  `down`, `sekimore-vm up` first: a connection starts no VM.
- `sekimore-vm ssh-config --remove` deletes the key and the configuration. The `Include` line does
  nothing then.

### Sizes

The zone VM gets half of the computer's memory (32 GiB at most; three eighths of less than 24 GiB), all
CPUs but two, and a disk that may grow to 160 GiB (less on a small disk: two fifths of it, and half of what
is free when the VM first starts, at most). Most of it is the sandbox's. `status` shows it,
`status -v` with the containers' parts.

| Memory of the computer | zone VM | sandbox | trusted |
|---|---|---|---|
| 16 GiB | 6 GiB | 4.0 GiB | 0.9 GiB |
| 32 GiB | 16 GiB | 13.2 GiB | 1.5 GiB |
| 64 GiB | 32 GiB | 27.9 GiB | 2.5 GiB |

The gw VM has 2 GiB more. Of 160 GiB of disk, sandbox may use 83, `/work` 51, trusted 16.

**The computer gets the memory back only at `down`.** What the VM has used once stays with it, also when
the work in it is over. If you need more of it for other programs, give the VM less: `memory` below.

Other sizes go into the host config; what you leave out is worked out from the rest:

```
sekimore-vm config vm.memory 12G
sekimore-vm config vm.cpus 8
sekimore-vm config vm.disk 300G
sekimore-vm config vm.work 100G             # /work, which both containers have
sekimore-vm config vm.sandbox.memory 10G    # also vm.trusted.*
sekimore-vm config vm.sandbox.cpus 6
sekimore-vm config vm.sandbox.disk 150G     # its root, home and nested containers
sekimore-vm config vm.zones.max 4            # zone VMs by name that run at once (the gw VM's next start)
```

- `up` puts the approved rules in force first and returns when both containers can be used. One that cannot within two minutes: exit 1 and its name, the
  VMs keep running.
- They count from the zone VM's next start (`down`, then `up`).
- **A disk grows for good.** It does not shrink: `up` refuses a smaller one and starts nothing. So it grows only
  when you write a larger number; nothing in it is lost. A part's number (`work`, or `disk` of sandbox or
  trusted) makes the whole disk larger too when it does not fit: 60 GiB more for sandbox may take the disk from
  160 GiB to 222. Without a number it keeps what it was made with. Memory, CPUs and processes follow the
  settings each time, both ways.
- What the disk's parts have is in `sizes.json` next to `disk.raw`. Put both back together from a copy. Without the
  record a disk stays as it is, and numbers for it are refused until one `up` without them has asked the VM.
- The disk is a sparse file and takes space only as it fills. When the computer itself has little left,
  `up` and `status` say so. With less than 5 GiB left, `up` starts nothing.
- A backup or copy program that does not know sparse files writes the disk's full size, up to 160 GiB: leave
  the VMs' disks out of the backup.
- The containers' parts always fit in the VM together with what it needs itself: a container that uses all
  of its own cannot take the other's.

Checks on Linux:

```
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

## Signed commits

Git in the sandbox can sign commits and tags with your SSH key, which stays in your ssh-agent. It is off
until both of these are there:

- in the project's `config.yml`, which you approve: `git_signing: true`
- in the host config, the key's fingerprint, as `ssh-keygen -lf ~/.ssh/id_ed25519.pub` prints it:

  ```
  sekimore-vm config git_signing.key SHA256:...
  ```

`approve` says what this gives, also while no key is there. Your yes counts for a key you write later,
too: the next `up` takes it without a question and says that signing with it is now on. A change of the
key counts at once for the host, and for the gateway from the next `up`; between the two nothing is signed.

- Your agent is the one at `SSH_AUTH_SOCK`; on Windows the pipe of its OpenSSH agent.
- Only signatures of git with this one key: no login, no other key, no list of them.
- Only the gateway keeps the trusted zone out. The host cannot tell which zone a request is from: it
  signs what the gw VM sends.
- Nobody sees what is signed, only its hash. Code in the zone can have any commit or tag signed in
  your name. Best use a key for this alone.
- `sekimore-vm status` says whether it is on and, if no signature can be given now, why.
- `log/daemon.log` has a line with the hash for each signature. If it cannot be written, there is
  no signature.
- After 10,000 signatures in the 24 hours from the first one it stops, for all zones: no person makes
  as many. `sekimore-vm status` says so. Look at the log, which has every hash and the time. If those
  are not yours, something in a zone or in the gw VM asked for them: take the key out of the agent
  (`ssh-add -d`) and make the VMs anew before you go on. `sekimore-vm down` and `up` lifts the stop, or
  the end of the 24 hours.
- With `ssh-add -c` the agent asks you each time. It cannot tell which zone asks or for what, and
  after a yes the next question can come at once. While a question is open, your own programs wait
  for the agent too.

## Signing in to a forge

Not tried with a real forge yet, only with a stand-in for one.

The gateway can add your token to the requests of a zone to GitHub, or to a GitHub Enterprise Server.
The zones never have it. The project's rules name it (`secrets:`, see sekimore-gw), you approve them, and:

```
sekimore-vm login github     # shows a page and a code; you open the page
sekimore-vm status           # whose token it is, or what to do
sekimore-vm logout github    # forgets it here, and says where to revoke it
```

- **By itself the token reaches every repository and project you can reach on that server.** It is the
  gateway that holds the zones to the approved rules. A gw VM that was taken over has the token.
- One sign-in is enough for all projects. A project cannot start one, nor choose what it asks for.
- The token is kept in the Keychain on macOS and in the Credential Manager on Windows (2560 bytes at
  most). There is none on Linux: it is in the daemon's memory until `down`.
- macOS may ask once after each new build whether sekimore-vm may read it. After a no it asks again in
  5 minutes at the earliest. Every program of your user can read it from the Credential Manager.
- **Before you type the code, look at the page**: the app and what it asks for have to be what `login`
  showed. If not, stop.
- Revoked or expired: a zone's requests are refused, with the command to run. After two refusals within
  an hour a zone does not get that token until you sign in again, or until the hour is over.
- `logout` does not cut a transfer that is under way: it already has the token. `sekimore-vm approve
  --withdraw` cuts it.
- `log/daemon.log` has when a token was given to which zone, at most one line a minute; never the token.

The sign-in runs as an OAuth app. On github.com it is the GitHub CLI's, unless you name another one in
the host config:

```
sekimore-vm config 'forges."github.com".oauth_client_id' ...
sekimore-vm config 'forges."github.com".scopes' '["repo", "project", "security_events"]'   # the default
```

- GitHub keeps 10 tokens for one user, app and set of scopes. One more ends a token that was never used,
  or else the one not used for the longest time. So signing in on many machines, or with `gh` and the
  same scopes, can end the token of a machine you seldom use. An app of your own has a count of its own.

To look at a project's rules and approve them before any of its code runs, start the gw VM alone
(macOS for now):

```
sekimore-vm up --gateway --json
sekimore-vm approve shop --file ~/src/shop/.sekimore/config.yml --json    # the look, changes nothing
sekimore-vm approve shop --file ~/src/shop/.sekimore/config.yml --id <version> --json
sekimore-vm up    # the zone VM beside it; the gw VM keeps running
```

- `up --gateway` starts the daemon if needed and the gw VM, and puts the approved rules in force again,
  as every start of the gw VM does. No zone VM starts, no image is fetched: without the gw VM's disk it
  stops and says `sekimore-vm fetch` (`fetch --json` for a program). One that runs is left as it is,
  and so is what runs beside it.
- `--json` prints the object of `status --json`. Exit codes: 0 when the gw VM runs and the approved
  rules are in force; 1 with `sekimore-vm: up: ...` on stderr; 2 for a usage error (`--fresh`, a name).
- While no zone VM runs, the containers get the gateway's files at the next `up`. `credentials set`
  works once rules that name the credential are approved. `down` stops everything.

For a program without a terminal, `login <name> --json` and `logout <name> --json` write one JSON object
on a line for each step to stdout, and nothing else. An error is a line too. The app and the scopes come
from the host config as above; the caller cannot choose them. The token is in no line.

```
{"step":"code","host":"github.com","user_code":"ABCD-1234","verification_uri":"https://github.com/login/device","expires_in":900,"app":"GitHub CLI","client_id":"178c6fc778ccc68e1d6a","scopes":["repo","project","security_events"]}
{"step":"done","login":"octocat","missing_scopes":[],"extra_scopes":[],"note":null,"host":"github.com","kept_in":"the Keychain","login_note":null}
{"step":"error","reason":"failed","error":"..."}
{"step":"error","reason":"expired","error":"the code was not typed in time: sign in again"}
{"step":"cancelled","by":"SIGTERM","kept":false,"note":"a token may still be kept if ..."}
{"kept":true,"revoke_url":"https://github.com/settings/applications","gateway":null,"store":null}
```

- `code`: show the page and the code, with `app` and `scopes` to compare the page with. `app` is null for
  an app of your own; `client_id` names it.
- The last line of `login` is `done`, `error` or `cancelled`. `logout` writes its one line.
- Exit codes: 0 after `done` (and after `logout` with `store` null); 1 after `error` or `cancelled`, or
  when `logout` could not delete the token (`store` says why); 2 for a usage error, which prints the
  usage on stderr and nothing on stdout, before the daemon is asked. A version without `--json` does
  the same, so a client can tell them apart.
- `done`: `login` may be null (kept, but whose it is could not be asked; `login_note` says why). `note`:
  the gateway may still use the earlier token.
- `error` has a `reason`: `expired` for a failure from 5 s before the code's end on (taken from the
  time, not from the text), and when `login` stops by itself 10 s after the end because the gateway
  said nothing; else `failed`.
- **Stopping**: SIGTERM, SIGINT, SIGHUP, Ctrl-C, and the end of stdin stop the sign-in at once, and the
  gateway stops asking the forge. So keep stdin open (a pipe) while it runs; `</dev/null` stops it at
  the start. On Windows, close stdin. A closed stdout is noticed only when the next line is written.
  The last line is `cancelled`, with `by` (`SIGTERM`, `SIGINT`, `SIGHUP` or `stdin`); `kept` is true if
  the token was kept before it stopped. If the page was approved just before, a token may be kept all
  the same: read `sekimore-vm status --json` afterwards.
- Clients ignore fields and steps they do not know.

For administrators:

- A GitHub Enterprise Server needs an OAuth app of its own: register one there with the device flow
  switched on, and give your people its client ID for `forges."<host>".oauth_client_id`. It is not a secret.
  Without it `login` stops and says so. A GitHub App will not do: its tokens end after hours.
- An organisation that restricts OAuth apps has to approve the app once. Until then its private
  repositories are refused or not found, though the sign-in worked.

### An upstream proxy

For a network that lets nothing out but through its proxy, also one behind a VPN of this computer:

```
sekimore-vm config proxy.url http://proxy.example:8080   # https:// for one that is spoken to over TLS
sekimore-vm config proxy.user gateway                    # if it wants a name and a password (Basic)
sekimore-vm config proxy.ca /path/to/proxy-ca.pem        # with https://, if no public CA signed its certificate
sekimore-vm proxy password             # asks for it; or give it on stdin
sekimore-vm up                         # puts the proxy in force
sekimore-vm proxy check                # whether the gateway reaches it
sekimore-vm proxy password --forget
```

- **What the zones, the forge relay and `login` send goes through it**, and nothing around it. If the
  gateway does not take it, both zones are closed. While it cannot be reached nothing goes out; `status`
  says why. The one exception: a host that an approved `allow_private` opens at a private address. The
  gateway connects to that itself, also while the proxy cannot be reached.
- Only you name it, on the host. No project can set or see it, and a zone is told only that there is no
  way out.
- The password is where the tokens are: the Keychain, the Credential Manager, elsewhere the daemon's
  memory. The gateway gets it for the proxy and the user of your settings only, and has it in memory only.
  One for another proxy or user is another one.
- **The proxy looks every name up itself, and where it connects to is not checked.** The gateway checks
  only its own DNS's answer. A name can be a host inside the proxy's network, most likely one that only
  the proxy knows, by a wildcard in the rules. `status` says so, and `approve` when a wildcard opens.
- `up` before anything is approved closes the zones too: the image's own rules know no proxy.
- What this computer itself does, such as building the images, does not use it.
- Not supported: a proxy on this computer (`127.0.0.1`), one that opens TLS itself, Kerberos, NTLM, PAC.

### Credentials for model providers

The approved rules can name credentials for a model provider (`model_credentials:`, see sekimore-gw's
README). The zone never has the value: the gateway puts it on the requests to the provider, and the
zone has placeholders.

```
sekimore-vm credentials set anthropic                  # asks for the value; or give it on stdin
sekimore-vm credentials set anthropic --expires 8h     # ends then (at most 7d; 7d without it)
sekimore-vm credentials set bedrock --profile dev      # aws-sigv4: an AWS profile on this computer
sekimore-vm credentials ls                             # names, kinds, zones, state; never a value
sekimore-vm credentials clear anthropic
```

- **The value is in the daemon's memory only**, and in the gateway's. `down` drops it; set it again after
  the next `up`. A restart of the gw VM or the gateway gets it again from the daemon.
- **It goes to the hosts the approved rules had when you set it**, read from the host's own copy of them.
  Rules approved later that send it to other hosts, or as another kind, drop it, and so do rules that no
  longer name it and the rules of another project: set it again.
- **An AWS profile is read here with the AWS CLI v2** (`aws configure export-credentials`): SSO, a
  role, a `credential_process`, access keys. The daemon reads it again before what it
  gave ends, while it runs. Of access keys only a session of STS (12 hours) goes to the gateway. After
  `aws sso login` has expired, `status` says so; sign in again and it is read again within a minute.
- **The AWS CLI runs with your rights, so it has to be yours.** `set` takes the first `aws` on the
  daemon's `PATH` and keeps its absolute path (`ls` shows it). It refuses one in a synced folder, or where
  everyone can write or another user has (Unix; the group may write, as in Homebrew's `/usr/local`: the
  computer is taken to be yours alone), and AWS settings files (`AWS_CONFIG_FILE`, `~/.aws`, `AWS_CA_BUNDLE`) in a
  synced folder. The AWS CLI starts in `/` with `HOME`, the AWS settings files, the proxy variables and
  little else: a `credential_process` that needs more of your shell fails there. The daemon itself
  starts in `/`, with only the variables it needs.
- The zones whose rules have a credential get its placeholders and the provider's settings as variables,
  in their containers only:

  | Credential | Variables |
  |---|---|
  | `aws-sigv4` | `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`, `AWS_SESSION_TOKEN`, `AWS_REGION`, `CLAUDE_CODE_USE_BEDROCK=1` |
  | `bearer` to `bedrock-runtime.REGION.amazonaws.com` | `AWS_BEARER_TOKEN_BEDROCK`, `AWS_REGION`, `CLAUDE_CODE_USE_BEDROCK=1` |
  | `header:x-api-key` to `api.anthropic.com` | `ANTHROPIC_API_KEY` |
  | `bearer` to `api.anthropic.com` | `ANTHROPIC_AUTH_TOKEN` |
  | `bearer` to `api.openai.com` | `OPENAI_API_KEY` |

  Others get none; `status -v` shows which a credential has. Of two that want one variable, the first in
  the rules has it. A zone image from before these variables refuses them: build it again.
- `status` and `status --json` (`daemon.credentials`) say which are set, missing, expiring or expired.

## Spikes

- [spike/wiring](spike/wiring/) — one gateway per wire, emulated with containers on Linux
- [spike/vz-wiring](spike/vz-wiring/) — the same wiring in vz VMs on an Apple-silicon Mac (Issue #3)
- [spike/win-cable](spike/win-cable/) — two OpenVMM VMs on Windows wired by a cable over vsock, no admin rights (Issue #2)
- [spike/ux](spike/ux/) — the journeys and a CLI mock for one `sekimore` command over three products: sekimore-desk, sekimore-vm and sekimore-gw (Issue #18)

License: Apache-2.0
