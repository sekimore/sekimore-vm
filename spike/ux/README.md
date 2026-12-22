<!-- Generated: edit README.in.md, then run `python3 make_readme.py`. -->
# spike/ux: one app, many projects (Issue #18)

What a person types and sees when sekimore-vm is one app that updates itself, and each project
keeps its own settings. Journeys first, then the rules they need, then the questions only a
person can decide. Nothing here runs a VM: `svm_mock.py` prints what the app would print.

```
alias sekimore-vm='python3 spike/ux/svm_mock.py'
sekimore-vm demo         # every journey below, in order
sekimore-vm reset        # then type the commands yourself
python3 spike/ux/test_mock.py
```

In the mock, type `sekimore-vm mock ssh shop.sandbox` for `ssh shop.sandbox`, and
`sekimore-vm mock in shop <command>` (or `mock in shop.trusted <command>`) for a command typed
inside a VM. `sekimore-vm mock ...` lines in the journeys stand for something outside the app:
the AI or a teammate editing a file, a release being published.

## Three principles

Every choice below is judged by these, in this order when they pull apart.

1. **Easy to picture.** A small model a person can draw from memory.
2. **Few steps.** One command per intent. More than two needs a reason.
3. **Safe to operate.** The safe action is the default. The dangerous ones (running in the
   wrong VM, leaking a secret, approving something unseen, deleting work) are explicit and hard
   to do by accident.

## The picture

```
 this computer                                                  owned by
 ┌────────────────────────────────────────────────────────────┐
 │ sekimore-vm: one app, one version                          │  the app (updates itself)
 │   host config + keychain: sizes, limits, ceiling, secrets  │  you, on this computer
 │                                                            │
 │   project "shop": one zone VM                              │
 │   ┌──────────────────────────────────────────────────────┐ │
 │   │ ┌─ sandbox zone ───────┐   ┌─ trusted zone ───────┐  │ │
 │   │ │ container            │   │ container            │  │ │  .sekimore/Dockerfile
 │   │ │  └ nested containers │   │  └ nested containers │  │ │  compose.yaml
 │   │ └──────────────────────┘   └──────────────────────┘  │ │
 │   │ /work: shared by both zones, no sync between them    │ │  folder `work`:
 │   └───────┬───────────────────────────┬──────────────────┘ │  kept in step with
 │      sandbox wire                trusted wire              │  the host, if you ask
 │   ┌───────┴───────────────────────────┴──────────────────┐ │
 │   │ gateway: applies the approved rules, adds secrets    │ │  .sekimore/config.yml
 │   └──────────────────────────┬───────────────────────────┘ │
 └─────────────────────────────┼──────────────────────────────┘
                              internet
```

Each project has **one zone VM**. Its two zones are containers in it that share `/work`: a file
deleted in one zone is gone in the other at once. A **folder** is kept in step between the zone VM
and, if you ask, the host. A project has one folder, `work`. Everything a zone sends goes through
the gateway, on its own wire.

### What a person has to learn

| Concept | One line |
|---|---|
| **The app** | One install, one version, and it updates itself. It brings the VM base image, the gateway with its built-in rules, the helper binaries, and what every container needs (sshd, docker, the guest agent). Nothing of it is ever copied into a repo. |
| **Project** | A name on this computer. It has one **zone VM** with two **zones** in it, sandbox and trusted, each a container; both see the same `/work`. **Sandbox**: where the AI agent runs, fenced. **Trusted**: where your credentials are trusted to run. Trusted does not mean safe: the tools there may be the AI agent's choice. |
| **The project's files** | Only what is the project's own: `.sekimore/config.yml` (the destinations and base images it needs) and `.sekimore/Dockerfile` (its environment). They travel through git, so a teammate gets them with `git pull`. The AI can edit them, so they are requests. |
| **Approve** | Nothing the project asks for takes effect until you have seen it and said yes. One command: `sekimore-vm approve <project>`. |
| **Host config and secrets** | Yours, on this computer, never in a repo and never in a VM: VM sizes, the memory limit, the ceiling, secret values. |

Five. Everything else follows from them or is looked up when needed: the schema number, the
ceiling, the two wires.

### What the app brings, what the project brings

In today's per-project tooling, the tool's template files are copied into every repo, so every
update is a manual, multi-step change per project. Here the line is drawn once:

| | The app brings (changes with the app) | The project brings (changes with git) |
|---|---|---|
| Network rules | built-in rules: OS package mirrors and the like | `.sekimore/config.yml`: its own destinations, the base images it uses, where a secret may go |
| Environment | a layer on top of every container: sshd, the docker daemon, the guest agent. Also the default environment for a project without a Dockerfile | `.sekimore/Dockerfile`: the project's tools, with no line about the app's layer |
| The app under development | nothing | `compose.yaml` |

- **Rules in effect = the app's built-in rules + the project's approved `config.yml`, cut by the
  host's ceiling.** `sekimore-vm config --show-origin` names the layer of every rule: app, project or ceiling.
- **The app's layer is added at build time**, after the project's Dockerfile, as static binaries
  copied into one folder (`/opt/sekimore`), so it needs no package manager and no particular
  libc on the base. An app update replaces the layer at the VM's next start and never asks for
  an edit to the Dockerfile. *Later spike item: confirm this on Debian, Alpine and a distroless
  base, the docker daemon included.*
- A repo with no `.sekimore/` gets no file written into it. It runs on what the app brings.
- No shared-policy subscription and no organisation-wide rules. A company-wide ceiling is a
  later feature of the commercial desktop app and out of scope here.

### Which file controls what

| Layer | Owner | Lives in | A change takes effect |
|---|---|---|---|
| Built-in rules, the container's app layer | the app | the app | with the app's update |
| VM size, limits, ceiling, folders | host config | this computer | memory, cpus, the disk file: one `reload`. The rest, the disk quota included: at once |
| Secret values | keychain | this computer | at the next request |
| Destinations, base images, secret destinations | `.sekimore/config.yml` | repo | after `approve`, at once, no restart |
| Port names (`ports:`) | `.sekimore/config.yml` | repo | at once, no approval: a name cannot widen access |
| Container | `.sekimore/Dockerfile` | repo | sandbox zone: built in the background, used from the next `reload`. Trusted zone: after `approve` |
| The app under development | `compose.yaml` | repo | `docker compose up` inside the container. The app does nothing |

Nothing is written twice:

- A compose service's published port becomes a URL by its service name. `ports:` in
  `config.yml` is only for listeners that have no compose service, or to rename one.
- No image name, tag or version of the app's own parts appears in any project file.
- A VM's size is in the host config only. A secret's value is in the keychain only.
- There is no `devcontainer.json`. The container is built from the Dockerfile and reached over ssh.

## The commands

The verbs and the output are the ones people already know from git, Vagrant and Docker.

| Command | From | Does |
|---|---|---|
| `clone <git-url> [name] [-b branch]` | git | a project from a repo: clone, show its requests, bring it up |
| `init <name>` / `init <folder> [name]` | git | a new empty project, or one from a folder on the host |
| `status [project]` | git | every project and its state, with a pointer only where it needs you; for one project, where it is and the command for each next step |
| `approve <project>` | git (`diff`, then a question) | what waits for approval, as a diff, then `approve? [y/N]`. Answering `n` is the way to just look |
| `restore <project>` | git | undo a mass delete or rewrite: puts the files back and resumes sync; one result line, the detail with `-v` |
| `config <key> [value]`, `config --list` | git | read or write the host config; silent on write |
| `config --show-origin <project> [key]` | git | every value in effect with the layer it comes from |
| `up` / `halt` / `reload <project>` | Vagrant | start, stop, restart; prints the name (`resumed <name> (1.5s)` for a suspended one) |
| `suspend <project>` | Vagrant | save the zone VM and free its memory; `up`, `ssh` and `open` resume it |
| `ssh <project> [--zone sandbox\|trusted]` | Vagrant | the same as `ssh <project>.sandbox` or `.trusted`. `--trusted` is short for `--zone trusted` |
| `exec [-i] [-t] <project> -- <command>` | Docker | run a command in the sandbox's container; also available inside the trusted zone |
| `destroy <project>` | Vagrant | delete the project's zone VM and disk; the answer is its name |
| `ls [-a] [-q] [--format T]` | Docker (`ps`) | the table of projects: running ones, `-a` all, `-q` names only |
| `inspect <project>` | Docker | everything about one project, as JSON |
| `logs <project>` | Docker | the container's build and start |
| `port <project>` | Docker | what listens, as URLs |
| `secret ls` / `set` / `rm` | Docker | names and whether set; never a value |
| `rename <project> <new-name>` | Docker | |
| `code <project> [--zone Z]`, `open <project> [name] [--zone Z]` | | VS Code over Remote-SSH; the browser |
| `setup`, `doctor`, `update`, `version` | | the app itself |

Rules and the environment are edited in the files, so the CLI is rarely used for editing, and
`sekimore-vm help` lists only the everyday commands, grouped the way `git help` does, one per
line. `help --all` lists the rest.

Output, the same everywhere:

- **Success is quiet.** Nothing where git prints nothing (`config`, `approve`, `secret set`,
  `rename`), the name where Docker prints the name (`up`, `suspend`, `halt`, `reload`), one result line
  from `update`.
- **`==> name: ...`** lines, Vagrant's, only for what takes long: fetching, cloning, building.
- **Tables only from list commands**: `ls`, `secret ls`, `port`, `status`. No other command prints a list
  of projects, a plan or a status as a side effect.
- **Errors**: one `error:` line and one `hint:` line with the command that fixes it.
- **Detail only when asked**: `-v`, `inspect`, `--format`, `config --show-origin`. Memory, CPU
  and disk figures appear there, and in an error or a `status` line when they are its cause, and
  nowhere else.
- **A question only where there is a decision**: an approval, restarting running projects,
  going back a version, destroying.
- **Do the obvious next step instead of naming it.** `ssh`, `code`, `up` and `exec` resume a
  suspended project or start a stopped one, and `open` resumes one; `clone` asks the approval inline; a
  missing secret is asked for where it is needed. A `hint:` is for what the app cannot decide.
- **Anything printed once can be found again** with `status <project>`: how to get in, the
  URLs, and every `hint:` that still applies.

## States

A project moves through a few states. `status <project>` always says which one it is in and,
one line each, what applies right now with the command that moves on.

```
              clone / init
                  │  (building, asked to approve: inline)
                  ▼
   ┌────────► running ──── suspend ────► suspended
   │            │  ▲                         │
   │          halt └──── up / ssh / open ────┘
   │            ▼                            │
   └── up / ── stopped ◄────── halt ─────────┘
       ssh      │
              destroy
                ▼
              (gone)
```

| State | Next | `status <project>` shows |
|---|---|---|
| (none) | `clone`, `init` | `no projects: sekimore-vm clone <git-url>` (bare `status`) |
| running | work; `suspend`, `halt` | `ssh shop.sandbox \| ssh shop.trusted \| sekimore-vm code shop`, and `open: <url>` for each listener |
| suspended | `ssh`, `code`, `exec`, `open` or `up` resume it in about 1.5 s | `resume: ssh shop.sandbox \| sekimore-vm up shop` |
| stopped | `ssh`, `code`, `exec` or `up` start it | `start: ssh shop.sandbox \| sekimore-vm up shop` |
| (gone) | | `error: shop: no such project`, `hint: sekimore-vm ls -a` |

Conditions on top of a state, each one line in `status <project>` only while it holds:

| Condition | Line |
|---|---|
| rules not approved: no network | `config.yml not approved: no network: sekimore-vm approve shop` |
| `config.yml` or the Dockerfile changed | `config.yml changed, Dockerfile changed (trusted zone): sekimore-vm approve shop` |
| a new Dockerfile built, settings changed | `new Dockerfile built: sekimore-vm reload shop` |
| a secret missing | `secret npm_token missing: sekimore-vm secret set npm_token` |
| a mass delete paused the sync to the host | `sync to the host paused, 412 files deleted: sekimore-vm restore shop` |
| the host folder moved | `host folder is gone: sekimore-vm config shop.folders.work <path>` |
| running for days | `zone VM running 9 days: sekimore-vm suspend shop` |
| disk quota at 85% or more, or a zone's root at its half of it | `disk 34G/40G: sekimore-vm config shop.disk 60G` (at once, no restart) |
| an app update waits (any project) | `sekimore-vm 0.5.0 is out: sekimore-vm update` |

Bare `status` is one line per project: its state, and only when something needs you the one
line above, or `2 things: sekimore-vm status shop`.

## Commands and lines per journey

What the person types (`mock` lines excluded) and how many lines the app prints, now and before
the one-zone-VM change. A journey that got longer is marked.

| Journey | Typed | Lines | Before | |
|---|---|---|---|---|
| 1. Install | 2 | 24 | 2 / 11 | longer |
| 2. New project | 3 | 22 | 3 / 22 |  |
| 3. Get in | 5 | 6 | 4 / 4 | longer |
| 4. Several projects at once | 8 | 55 | 8 / 53 | longer |
| 5. Change a rule | 5 | 34 | 5 / 31 | longer |
| 6. The environment | 6 | 17 | 6 / 18 |  |
| 7. Two zones per project | 10 | 21 | 10 / 22 |  |
| 8. Secrets | 4 | 9 | 4 / 9 |  |
| 9. A project config written for a newer app | 2 | 11 | 2 / 8 | longer |
| 10. The app updates itself | 4 | 14 | 4 / 14 |  |
| 11. Teammates on older and newer apps, same repo | 1 | 7 | 1 / 7 |  |
| 12. Destroy a project, halt everything, rename | 4 | 6 | 4 / 6 |  |
| 13. An update that breaks, and going back | 7 | 17 | 7 / 17 |  |
| 14. Run something in the sandbox | 5 | 6 | 5 / 6 |  |
| 15. Deploy from the trusted zone | 9 | 18 | 9 / 18 |  |
| 16. The AI agent points a known secret at a new host | 2 | 17 | 2 / 17 |  |
| 17. A zone VM left running for days, suspend | 8 | 20 | 4 / 6 | longer |

- 1: `help` is grouped and one command per line, like `git help`.
- 3: `status shop` is shown for coming back later; the journey itself needs no more.
- 4, 5, 9: `status` is one line per project, stopped ones included.
- 17: `suspend`, a resume by `ssh`, and a session that ended are new steps.

## Journeys

Steps count what the person types. `mock` lines are not steps.

### 1. Install

**Steps: 2** (install, first run). No admin rights at any point.

```sh
brew install sekimore/tap/sekimore-vm        # or: curl -fsSL <release-url>/install.sh | sh
```

- Homebrew, or a script that unpacks into `~/.local`. Ad-hoc signed for now; a Developer ID
  signature and notarization later change nothing in these steps.
- This is the macOS package. Windows and Linux differ in the package and in the helper
  binaries inside it, not in the steps.
- vfkit and gvproxy are inside the package. They have the app's version and are never fetched
  or updated separately, so there is no second thing to keep current.

```console
$ sekimore-vm setup
==> sekimore-vm: fetching the VM base image and the gateway image (423 MB)
==> sekimore-vm: adding to ~/.ssh/config: Include ~/.config/sekimore-vm/ssh_config
```

- The two images are the only large download.
- The ssh line is added once and announced. The file it includes is the app's; the person's own
  entries are never edited.
- `sekimore-vm doctor` lists the checks.
- `help` shows the handful of commands that cover a normal day:

```console
$ sekimore-vm help
usage: sekimore-vm <command> [-v]

start a project
   clone <git-url> [name] [-b BRANCH]        a project from a repo
   init <name> | <folder> [name]             an empty project, or one from a folder

work in a project
   ssh <project> [--zone sandbox|trusted]    a shell in a zone
   code <project> [--zone sandbox|trusted]   VS Code in a zone
   open <project> [name] [--zone Z]          open a service in the browser

see and approve
   status [project]                          state, and what next
   ls [-a] [-q] [-v] [--format T]            list projects
   approve <project>                         see and approve what it asks for

project lifecycle
   up <project> ...                          start, or resume
   suspend <project> ...                     save and free its memory
   halt <project> ... | --all                stop

'sekimore-vm help --all' lists every command.
```
- Skipping `setup` is fine: the first `clone` or `init` runs it.

### 2. New project

**Steps: 1** (`clone` or `init`) from a URL, a folder or a name to "ssh in / VS Code open". The approval and the
secret prompt are inline.

A teammate's repo that already has both files:

```console
$ sekimore-vm clone git@git.example.com:team/shop.git
==> shop: cloning
--- /dev/null
+++ shop: .sekimore/config.yml
+image   debian:13
+allow   github.com
+allow   registry.npmjs.org
+trusted add *.cloud.example.com
+trusted remove registry.npmjs.org
+secret  npm_token -> registry.npmjs.org (sandbox)
--- /dev/null
+++ shop: .sekimore/Dockerfile
+FROM debian:13
+RUN apt-get update && apt-get install -y git nodejs npm
approve? [y/N] y
secret npm_token (Enter to skip):
==> shop: building
==> shop: up (ssh shop.sandbox)
```

- Only the project's own rules are in the file and on screen. The app's built-in rules and the
  layer it adds to the container are not the project's to carry.
- The rules are shown before anything is applied. The AI agent can edit `config.yml`, so the file
  is a request, here and at every later change.
- The Dockerfile is shown too: the trusted zone, where you have more rights, is built only from a
  Dockerfile you have seen (Issue #9).
- A secret this computer already has gets a `!` line, and a question of its own, when this
  project would send it somewhere no approved rule does (journey 16).
- A secret the repo names and this computer lacks is asked for on the spot. Enter skips it;
  `status` then keeps showing the one command that fixes it.

A repo that has neither file, and a brand-new project (`sekimore-vm init <folder>` works the
same way for a folder on the host):

```console
$ sekimore-vm clone git@git.example.com:team/tool.git
==> tool: cloning
==> tool: building
==> tool: up (ssh tool.sandbox)
$ sekimore-vm init notes
==> notes: building
==> notes: up (ssh notes.sandbox)
```

- Nothing is written into the repo, and there is nothing to approve: the project runs on the
  app's default environment and built-in rules until it adds a file of its own.

### 3. Get in: ssh and VS Code

**Steps: 1.**

```console
$ ssh shop.sandbox
shop.sandbox:/work$
$ sekimore-vm code shop
```

- `ssh <project>.sandbox` lands in the sandbox's container, not in the zone VM around it.
  `ssh <project>.trusted` lands in the trusted zone. Same names for VS Code Remote-SSH.
- The prompt says where you are (`shop.sandbox`, `shop.trusted`), and so does the VS Code window
  title. `sekimore-vm ssh shop [--zone trusted]` is the same thing spelled Vagrant's way.
- The zone VM itself is entered only to debug the app: `sekimore-vm debug shell <project>` (not in
  the mock). It has no ssh name, so nobody ends up there by habit.

A stopped project starts when you connect:

```console
$ sekimore-vm halt shop
shop
$ ssh shop.sandbox
==> shop: starting
shop.sandbox:/work$
```

`status <project>` says how to get in, any time later:

```console
$ sekimore-vm status shop
shop: running
  ssh shop.sandbox | ssh shop.trusted | sekimore-vm code shop
```

- `sekimore-vm ssh shop [--zone trusted]` needs no ssh config line, for a terminal where it is missing.

### 4. Several projects at once

**Steps: 1 per project.** There is no "current project": every command names its project, so a
command in the wrong terminal cannot hit the wrong one.

```console
$ sekimore-vm clone git@git.example.com:team/blog.git
==> blog: cloning
--- /dev/null
+++ blog: .sekimore/config.yml
+image   debian:13
+allow   github.com
+allow   registry.npmjs.org
+trusted add deploy.example.com
+secret  deploy_token -> deploy.example.com (trusted)
+secret  npm_token -> registry.npmjs.org (sandbox)
--- /dev/null
+++ blog: .sekimore/Dockerfile
+FROM debian:13
+RUN apt-get update && apt-get install -y git hugo
approve? [y/N] y
secret deploy_token (Enter to skip):
hint: sekimore-vm secret set deploy_token
error: blog: not enough memory (3G free, needs 4G)
hint: sekimore-vm halt <project>
$ sekimore-vm halt tool notes
tool
notes
$ sekimore-vm up blog
secret deploy_token (Enter to skip):
==> blog: building
blog
$ sekimore-vm status
blog   running  secret deploy_token missing: sekimore-vm secret set deploy_token
notes  stopped
shop   running
tool   stopped
```

- All running zone VMs together stay under `limits.memory`, one per project. A project that does not fit is not
  started, and nothing else is stopped for you. This is the one place memory is mentioned
  unasked: it is the cause.
- A missing secret never stops a project. `up` offers the prompt when a terminal is attached;
  Enter skips it, the project starts anyway, and `status` keeps showing it. Only the requests
  that need the secret fail (journey 7).
- CPUs are shared, not reserved: a zone VM uses at most its `cpus`, and a busy one slows the others.

The same repo twice (a second branch, a second copy) is a second project with its own name,
zone VM, folder and approvals:

```console
$ sekimore-vm clone git@git.example.com:team/shop.git
error: shop: already a project here
hint: sekimore-vm clone git@git.example.com:team/shop.git shop-2
$ sekimore-vm clone git@git.example.com:team/shop.git shop-fix -b fix
==> shop-fix: cloning
--- /dev/null
+++ shop-fix: .sekimore/config.yml
+image   debian:13
+allow   github.com
+allow   registry.npmjs.org
+trusted add *.cloud.example.com
+trusted remove registry.npmjs.org
+secret  npm_token -> registry.npmjs.org (sandbox)
--- /dev/null
+++ shop-fix: .sekimore/Dockerfile
+FROM debian:13
+RUN apt-get update && apt-get install -y git nodejs npm
approve? [y/N] y
==> shop-fix: building
==> shop-fix: up (ssh shop-fix.sandbox)
```

The list, when asked for, and with `-a -v` everything about every project:

```console
$ sekimore-vm ls
NAME      STATUS
blog      running
shop      running
shop-fix  running
$ sekimore-vm ls -a -v
NAME      STATUS   FROM             RULES     ENV                 MEMORY  CPUS  DISK
blog      running  team/blog @main  a5b6900   Dockerfile 0b35aaf  4G      2     4G/40G
notes     stopped  (new here)       app only  app default         4G      2     4G/40G
shop      running  team/shop @main  4f4e67c   Dockerfile 99406e6  4G      2     4G/40G
shop-fix  running  team/shop @fix   4f4e67c   Dockerfile 99406e6  4G      2     4G/40G
tool      stopped  team/tool @main  app only  app default         4G      2     4G/40G
```

### 5. Change a rule

**Steps: 1** (`approve`). The edit itself is made by the AI, or by you in the editor.

```console
$ sekimore-vm mock edit shop --allow api.example.com
(mock) shop: .sekimore/config.yml: + allow_domains: api.example.com
$ sekimore-vm status
blog      running  secret deploy_token missing: sekimore-vm secret set deploy_token
notes     stopped
shop      running  config.yml changed: sekimore-vm approve shop
shop-fix  running
tool      stopped
$ sekimore-vm approve shop
--- shop: approved 4f4e67c
+++ shop: .sekimore/config.yml
+allow   api.example.com
approve? [y/N] y
```

Where a value comes from:

```console
$ sekimore-vm config --show-origin shop
app:0.4.0                                          allow=deb.debian.org
project:.sekimore/config.yml@faaaac3               image=debian:13
project:.sekimore/config.yml@faaaac3               allow=github.com
project:.sekimore/config.yml@faaaac3               allow=registry.npmjs.org
project:.sekimore/config.yml@faaaac3               allow=api.example.com
sandbox (base)                                     trusted.allow=github.com
project trusted -                                  trusted.allow=registry.npmjs.org (removed)
sandbox (base)                                     trusted.allow=api.example.com
project trusted +                                  trusted.allow=*.cloud.example.com
project:.sekimore/config.yml@faaaac3               secret.npm_token.to=registry.npmjs.org (sandbox)
keychain                                           secret.npm_token=(set, shared)
project:.sekimore/config.yml                       port.admin=9000
project:.sekimore/Dockerfile                       environment=99406e6
app:0.4.0                                          environment.layer=sshd, docker, guest agent
host:~/.config/sekimore-vm/config.toml [defaults]  memory=4G
host:~/.config/sekimore-vm/config.toml [defaults]  cpus=2
host:~/.config/sekimore-vm/config.toml [defaults]  disk=40G
host:~/.config/sekimore-vm/config.toml [defaults]  disk_file=100G
```

The ceiling is the host's last word. A project file cannot open what it denies:

```console
$ sekimore-vm config ceiling.deny_domains gist.github.com
$ sekimore-vm mock edit blog --allow gist.github.com
(mock) blog: .sekimore/config.yml: + allow_domains: gist.github.com
$ sekimore-vm approve blog
--- blog: approved a5b6900
+++ blog: .sekimore/config.yml
+allow   gist.github.com
warning: gist.github.com stays blocked by your ceiling
approve? [y/N] y
```

### 6. The environment: Dockerfile and compose

**Steps: 1 for the sandbox zone** (`reload`, when you choose), **1 more for the trusted zone**
(`approve`). Nobody runs a "rebuild".

```console
$ sekimore-vm mock edit shop --dockerfile RUN apt-get install -y ripgrep
(mock) shop: .sekimore/Dockerfile: + RUN apt-get install -y ripgrep
$ sekimore-vm status
blog      running  secret deploy_token missing: sekimore-vm secret set deploy_token
notes     stopped
shop      running  2 things: sekimore-vm status shop
shop-fix  running
tool      stopped
$ sekimore-vm reload shop
==> shop: building
shop
$ sekimore-vm approve shop
--- shop: approved 99406e6 (trusted zone)
+++ shop: .sekimore/Dockerfile
+RUN apt-get install -y ripgrep
approve? [y/N] y
```

- The sandbox zone builds the new image in the background as soon as the Dockerfile changes, under
  the sandbox's network rules. The running container is not touched until `reload`, so no
  session is cut without being asked. A stopped project simply starts on the new image.
- A build that fails leaves the old container running, and `status` says so.
- The trusted zone keeps the Dockerfile you approved until you approve the new one.

The app under development:

```console
shop.sandbox:/work$ docker compose up -d
 Container work-db-1  Started
 Container work-web-1  Started
$ sekimore-vm port shop
NAME  ZONE     URL
web   sandbox  http://web.shop.localhost:8800/
$ sekimore-vm open shop web
http://web.shop.localhost:8800/
```

- A compose service that publishes a port gets `http://<service>.<project>.localhost:8800/`,
  with no entry in `config.yml`. The same service in the trusted zone is
  `http://<service>.<project>.trusted.localhost:8800/`.
- A listener with no compose service and no name in `ports:` (a server started by hand) is
  `http://<port>.<project>.localhost:8800/`.
- Nested containers (started by compose or docker) sit behind the same wire as the container: their outbound
  traffic follows the project's approved rules with nothing to configure.
- A secret reaches a compose service the same way as anything else: the gateway adds it on the
  way out. The service never holds it.

### 7. Two zones per project: the AI agent prepares, you finish

**Steps: 0 to hand over.** The two zones share `/work`: what the AI agent writes is in the
trusted zone at once, and the other way round.

```console
$ sekimore-vm mock ai-work blog
(mock) blog: the AI agent built the site into public/ on branch release
blog.sandbox:/work$ curl -sI https://deploy.example.com/
curl: (56) CONNECT tunnel failed, response 403
sekimore-gw: deploy.example.com is allowed from blog's trusted zone only
$ ssh blog.trusted
blog.trusted:/work$
blog.trusted:/work$ git commit -m release
[release 4b1e7c2] release
```

- The sandbox zone cannot reach the deploy host; the trusted zone can.
- The trusted zone adds no defenses against code the AI agent wrote: git hooks and `.envrc` run
  as they would on the person's own machine. The person runs it with their own credentials.

A request that needs a secret this computer does not have fails at the gateway with a message
the caller sees, the AI agent included, and the host gets one notification. Setting the secret
is the whole fix; nothing restarts:

```console
blog.trusted:/work$ curl -sI https://deploy.example.com/
curl: (56) CONNECT tunnel failed, response 403
sekimore-gw: secret deploy_token not set on the host
(mock) host notification: blog needs the secret deploy_token. sekimore-vm secret set deploy_token
$ sekimore-vm secret set deploy_token
value:
blog.trusted:/work$ curl -sI https://deploy.example.com/
HTTP/2 200
(mock) the gateway added the secret deploy_token on the way out
```

- The gateway adds the token on the way out. The value is in neither zone.
The same app in both zones has two URLs, and the list says which zone:

```console
blog.trusted:/work$ docker compose up -d
 Container work-web-1  Started
$ sekimore-vm port blog
NAME  ZONE     URL
web   trusted  http://web.blog.trusted.localhost:8800/
```

A mass delete is in both zones at once. It does not reach the host folder on its own, and
`restore` puts it back:

```console
$ sekimore-vm mock mass-delete blog
(mock) blog: the AI agent ran `rm -rf src/` (412 files)
$ sekimore-vm approve blog
--- blog: synced
+++ blog: zone VM
-src/ (412 files)
approve? [y/N] n
hint: sekimore-vm restore blog
$ sekimore-vm restore blog
blog: restored src/ (412 files)
```

| Step in a handoff | Explicit? |
|---|---|
| AI agent writes files, a branch, a build | no: both zones see the same `/work` |
| Person edits, commits, hands back | no: the same |
| AI agent changes `config.yml` | yes: `approve` |
| AI agent changes the Dockerfile, for the trusted zone | yes: `approve` |
| Many files deleted or rewritten at once | yes: `approve`, or `restore` |

### 8. Secrets

**Steps: 0 to set**: a missing secret is asked for where it is needed (`clone`, `approve`,
`up`, `ssh`). **1** to rotate.

```console
$ sekimore-vm secret ls
NAME          SET  USED BY
deploy_token  yes  blog
npm_token     yes  blog, shop, shop-fix
$ sekimore-vm secret set npm_token
value:
$ sekimore-vm secret set npm_token --project blog
value:
$ sekimore-vm config --show-origin blog secret
project:.sekimore/config.yml@cc1e6d5  secret.deploy_token.to=deploy.example.com (trusted)
project:.sekimore/config.yml@cc1e6d5  secret.npm_token.to=registry.npmjs.org (sandbox)
keychain                              secret.deploy_token=(set, shared)
keychain                              secret.npm_token=(set, own)
```

- A project file names a secret and says where the gateway may send it. It never holds a value.
- One name is one value on this computer, shared by every project that names it: rotate once.
  A project can have its own value under the same name with `--project`.
- A teammate who lacks a secret sees it in `clone` (journey 2) and in `status` (journey 4), by
  name, with the command that sets it. A value is never printed by any command.

### 9. A project config written for a newer app

**Steps: 0.** A teammate on a newer app pushed a file this app cannot read. Meanwhile the app
has already fetched the newer version by itself:

```console
$ sekimore-vm mock edit shop-fix --allow-url https://api.example.com/v1/
(mock) shop-fix: .sekimore/config.yml: + allow_urls: https://api.example.com/v1/
$ sekimore-vm mock edit shop-fix --schema 2
(mock) shop-fix: .sekimore/config.yml: schema: 2
$ sekimore-vm mock release 0.5.0
(mock) sekimore-vm 0.5.0 is published
$ sekimore-vm status
sekimore-vm 0.5.0 downloaded: used from the next up
blog      running
notes     stopped
shop      running
shop-fix  running  config.yml needs a newer app: sekimore-vm update
tool      stopped
$ sekimore-vm approve shop-fix
error: shop-fix: .sekimore/config.yml needs a newer app
hint: sekimore-vm update
```

The project keeps running on the rules approved before. The new file is not applied in part.

### 10. The app updates itself

**Steps: 0.** Nobody has to remember to update. The app downloads a new version in the
background and switches where no running work is cut: when nothing runs, or as a project
starts. `status` says so until then (journey 9).

```console
$ sekimore-vm reload shop-fix
==> sekimore-vm: updated itself, 0.4.0 -> 0.5.0
shop-fix
$ sekimore-vm ls
NAME      STATUS
blog      running (on 0.4.0)
shop      running (on 0.4.0)
shop-fix  running
```

- The project that restarted is on the new version. The ones that kept running were not
  touched; `ls` shows which, and they follow at their own next start.
- No file in any project is rewritten. Approvals stay valid.

The file from journey 9 can now be read, and is approved like any other change:

```console
$ sekimore-vm approve shop-fix
--- shop-fix: approved 4f4e67c
+++ shop-fix: .sekimore/config.yml
+schema  2
+allow   https://api.example.com/v1/ (URL prefix)
warning: teammates need sekimore-vm 0.5.0 or newer
approve? [y/N] y
```

**Steps: 1** for "now": `sekimore-vm update` moves what still runs the older version, after one
question. With nothing running it does not ask.

```console
$ sekimore-vm update
restart 2 running projects now? [y/N] y
restarted blog, shop
```

`sekimore-vm config updates.auto off` turns the automatic part off; `status` then shows the new
version with `sekimore-vm update`.

### 11. Teammates on older and newer apps, same repo

**Steps: 0** while nobody uses a newer feature. The app never rewrites `config.yml` on its own,
so a newer app leaves a file every older teammate can still read.

| Teammate's app | File in the repo | What they see |
|---|---|---|
| newer | older schema | Works. No warning, no rewrite |
| older | newer schema | Journey 9: keeps the approved rules, `status` says `sekimore-vm update` |

The first use of a newer feature is the one moment the file's schema moves. The app shows the
change to the file and asks once:

```console
$ sekimore-vm mock edit shop --allow-url https://api.example.com/v2/
(mock) shop: .sekimore/config.yml: + allow_urls: https://api.example.com/v2/
$ sekimore-vm approve shop
--- shop: approved faaaac3
+++ shop: .sekimore/config.yml
+schema  2
+allow   https://api.example.com/v2/ (URL prefix)
warning: .sekimore/config.yml will be rewritten to schema 2; teammates need sekimore-vm 0.5.0 or newer
write the file and approve? [y/N] y
```

### 12. Destroy a project, halt everything, rename

**Steps: 1 each.**

```console
$ sekimore-vm destroy blog
warning: blog: 1 changed file not pushed
type the project name to destroy it: blog
$ sekimore-vm secret ls
NAME       SET  USED BY
npm_token  yes  shop, shop-fix
```

- Destroying deletes the work folder inside the zone VM, so the command warns about what was not
  pushed and wants the project's name typed, not `y`.
- No secret is left behind: the project's own values go, and a shared value goes when no other
  project names it.

```console
$ sekimore-vm halt --all
shop
shop-fix
$ sekimore-vm rename shop-fix shop2
```

### 13. An update that breaks, and going back

**Steps: 0** when a new version cannot start: the app goes back by itself.

```console
$ sekimore-vm up shop
shop
$ sekimore-vm mock release 0.5.1
(mock) sekimore-vm 0.5.1 is published
$ sekimore-vm mock break 0.5.1
(mock) the gateway of 0.5.1 will fail to start
$ sekimore-vm update
restart 1 running project now? [y/N] y
error: 0.5.1 failed its health check; back on 0.5.0
```

Asking for a rollback after that does not go one more version down. It says what already
happened:

```console
$ sekimore-vm update --rollback
already back on 0.5.0 (0.5.1 failed its health check)
hint: sekimore-vm update --to 0.4.0
```

**Steps: 1** to go back by choice, always after a question. A project whose approved rules need
the newer app does not run on the older one: not on a partial reading of them, and not on an
older approval.

```console
$ sekimore-vm update --to 0.4.0
shop, shop2 cannot run on 0.4.0. go back to 0.4.0? [y/N] y
back on 0.4.0; stopped shop
$ sekimore-vm up shop
error: shop: its approved rules need a newer app
hint: sekimore-vm update
```

Updating again needs no question, since nothing runs, and starts what the step back had stopped:

```console
$ sekimore-vm update
updated to 0.5.0; started shop
$ sekimore-vm ls -a
NAME   STATUS
notes  stopped
shop   running
shop2  stopped
tool   stopped
```

### 14. Run something in the sandbox

**Steps: 1**, from the host or from inside the trusted zone, the way `docker exec` works.

```console
$ sekimore-vm exec shop -- npm test
12 passing
```

Inside the trusted zone the same command is a small client. It reaches the host, and the host
relays into the sandbox zone's container:

```console
$ ssh shop.trusted
shop.trusted:/work$
shop.trusted:/work$ sekimore-vm exec shop -- npm test
12 passing
shop.trusted:/work$ sekimore-vm exec shop -- cat release-notes.txt
Release 1.2: faster checkout
warning: removed 2 control sequences from the sandbox's output (--raw keeps them)
shop.trusted:/work$ sekimore-vm exec -it shop -- bash
shop.sandbox:/work$
```

- The command runs with the sandbox's rights and under the sandbox's network rules, not yours.
- The output comes from the sandbox. Sequences that could set the window title, write the
  clipboard or redraw a fake prompt are removed, and the client says so. `--raw` keeps them.
- With `-it` the prompt is the sandbox's, `shop.sandbox`, as with `ssh shop.sandbox`.

### 15. Deploy from the trusted zone

**Steps: 1**, the answer to one prompt on the host (a plugin adds one `approve` and one `config` per person, once). The trusted zone's rules are the sandbox's
rules plus and minus a few lines, written in the same file:

```yaml
allow_domains:            # the sandbox's rules, and the base of the trusted zone's
  - github.com
  - registry.npmjs.org
trusted:                  # only what differs for the trusted zone
  add:
    - "*.cloud.example.com"
  remove:
    - registry.npmjs.org
```

`approve` showed these lines with the rest (journey 2). A person can add their own extras in
the host config, and `--show-origin` marks where each rule of the trusted zone comes from:

```console
$ sekimore-vm config shop.trusted.add status.example.com
$ sekimore-vm config --show-origin shop trusted
sandbox (base)     trusted.allow=github.com
project trusted -  trusted.allow=registry.npmjs.org (removed)
sandbox (base)     trusted.allow=api.example.com
project trusted +  trusted.allow=*.cloud.example.com
host trusted +     trusted.allow=status.example.com
```

Cloud credentials are not sekimore-vm's business. A plugin of the gateway issues them (here
AWS short-lived credentials), for the trusted wire only, after you say yes on the host. The
split is the one every setting follows:

- **Which plugin, and its rules, are in `.sekimore/config.yml`.** Shared through git. Adding or
  changing one is a rule change: it waits for `approve`, like a new domain.
- **Your own values are in the host config**, `~/.config/sekimore-vm/config.toml`: role name,
  keys. Never in the repo. Until they are set the plugin issues nothing, and says which one is
  missing.

```yaml
plugins:
  aws-sts:
    wire: trusted
    allow: "s3:PutObject on shop-site/*"
```

```toml
[plugins.aws-sts]
role = "arn:aws:iam::111122223333:role/shop-deploy"
access_key_id = "AKIAEXAMPLE"
```

```console
$ sekimore-vm mock edit shop --plugin aws-sts
(mock) shop: .sekimore/config.yml: + plugins: aws-sts
$ sekimore-vm approve shop
--- shop: approved 114f1e9
+++ shop: .sekimore/config.yml
+plugin  aws-sts (trusted): s3:PutObject on shop-site/*
approve? [y/N] y
shop.trusted:/work$ ./deploy.sh
deploy.sh: no credentials
sekimore-gw: aws-sts: role is not set on this computer (sekimore-vm config plugins.aws-sts.role <value>)
$ sekimore-vm config plugins.aws-sts.role arn:aws:iam::111122223333:role/shop-deploy
$ sekimore-vm config plugins.aws-sts.access_key_id AKIAEXAMPLE
$ sekimore-vm config --show-origin shop plugin
project:.sekimore/config.yml@1912440                      plugin.aws-sts=trusted: s3:PutObject on shop-site/*
host:~/.config/sekimore-vm/config.toml [plugins.aws-sts]  plugin.aws-sts.role=arn:aws:iam::111122223333:role/shop-deploy
host:~/.config/sekimore-vm/config.toml [plugins.aws-sts]  plugin.aws-sts.access_key_id=AKIAEXAMPLE
shop.sandbox:/work$ ./deploy.sh
deploy.sh: no credentials
shop.trusted:/work$ ./deploy.sh
(mock) host prompt: shop.trusted asks the gateway plugin aws-sts for credentials (role arn:aws:iam::111122223333:role/shop-deploy): allow? [y/N] y
deploy.sh: deployed
```

- What is issued is short-lived, handed to the process that asked, and not written in the zone VM.
- The prompt names the project, the zone, the plugin and the role.
- The plugin's own secret parts stay in the gateway's store, as with any secret.
- The sandbox gets nothing, whatever the file says.

### 16. The AI agent points a known secret at a new host

**Steps: 1 more question**, only when it matters. A secret is typed once. When `config.yml`
sends one this computer already has to a destination no approved rule sends it to, `approve`
marks it with a `!` line and asks about that item on its own, even if the rest of the diff
is fine and even with `--yes`. Declining leaves the old rules running and approves nothing.

```console
$ sekimore-vm mock edit shop --secret-to npm_token=api.example.net
(mock) shop: .sekimore/config.yml: secrets: npm_token: to: api.example.net
$ sekimore-vm approve shop
--- shop: approved 1912440
+++ shop: .sekimore/config.yml
-secret  npm_token -> registry.npmjs.org (sandbox)
+allow   api.example.net
+secret  npm_token -> api.example.net (sandbox)
!secret npm_token sent to a NEW destination: api.example.net
approve? [y/N] y
send npm_token to api.example.net? [y/N] n
$ sekimore-vm approve shop
--- shop: approved 1912440
+++ shop: .sekimore/config.yml
-secret  npm_token -> registry.npmjs.org (sandbox)
+allow   api.example.net
+secret  npm_token -> api.example.net (sandbox)
!secret npm_token sent to a NEW destination: api.example.net
approve? [y/N] y
send npm_token to api.example.net? [y/N] y
```

- No retyping: the value stays in the keychain, bound to the destinations you approved.
- Only a known secret is marked. A secret this computer lacks is asked for after the approval, as before.

### 17. A zone VM left running for days, suspend

**Steps: 0** to be told, **1** to suspend. `status` names a zone VM that has run for 3 days or
more, one line per project, with the command that suspends it. Nothing is suspended for you.

```console
$ sekimore-vm status
notes  stopped
shop   running
shop2  stopped
tool   stopped
$ sekimore-vm mock wait 9
(mock) 9 days later
$ sekimore-vm status
notes  stopped
shop   running  zone VM running 9 days: sekimore-vm suspend shop
shop2  stopped
tool   stopped
```

`suspend` saves the zone VM in about 0.7 s and returns its memory at once. Nothing in it keeps
running, so an open ssh session ends. `up`, `ssh` and `open` resume it in about 1.5 s, with one
line:

```console
$ sekimore-vm suspend shop
shop
$ sekimore-vm ls
NAME  STATUS
shop  suspended
shop.trusted:/work$ git commit -m release
Connection to shop.trusted closed by remote host.
$ ssh shop.sandbox
resumed shop (1.5s)
shop.sandbox:/work$
```

`halt` still stops it fully:

```console
$ sekimore-vm halt shop
shop
$ sekimore-vm status
notes  stopped
shop   stopped
shop2  stopped
tool   stopped
```

- The threshold is a constant of the mock (`STALE_DAYS`), and `mock wait <days>` moves its clock.
- A running zone VM also keeps the version it started on (`ls` shows it); this is the reminder.

## The rules

### Where each setting lives

| Setting | Place | Shared | Written with |
|---|---|---|---|
| Built-in rules, the container's app layer | the app | with the app | nobody: they change with the app |
| The project's destinations, base images, secret destinations, port names, what differs for the trusted zone (`trusted:`) | `.sekimore/config.yml` | git | an editor |
| Your own extras for a project's trusted zone | host config `[projects.<name>]` | no | `sekimore-vm config <project>.trusted.add <domains>` |
| Which gateway plugin a project uses, and its rules | `.sekimore/config.yml` `plugins:` | git | an editor, then `approve` |
| Your values for a plugin (role, keys) | host config `[plugins.<name>]` | no | `sekimore-vm config plugins.<name>.<key> <value>` |
| Container | `.sekimore/Dockerfile` | git | an editor |
| Zone VM size (memory, cpus, disk quota, disk file), the host side of a folder (`folders.work`), per project | host config `[projects.<name>]` | no | `sekimore-vm config <project>.<key> <value>` or an editor |
| Defaults, memory limit, ceiling, automatic updates, the names proxy | host config `[defaults]` `[limits]` `[ceiling]` `[updates]` `[names]` | no | `sekimore-vm config` or an editor |
| Secret values | OS keychain | no | `sekimore-vm secret set` |
| Approvals | the app's state | no | `sekimore-vm approve` |

- Order for a host setting: `[projects.<name>]`, then `[defaults]`, then built in.
- What the gateway runs: the app's built-in rules plus the approved copy of the project's rules,
  cut down by `[ceiling]`.
- `sekimore-vm config --show-origin <project> [key]` prints each value in effect with the layer it came from
  (app, project, ceiling, host config, keychain), and for project rules the approval it belongs
  to. It is the only place to look.

### Versioning the project config

- `config.yml` carries one integer: `schema: N`. No minimum app version and no feature flags: a
  person compares one number, and the app knows which schemas it reads.
- An app reads every schema from 1 up to its own newest. Dropping an old schema, if it ever
  happens, is announced one version ahead in `status`.
- **Newer app, older file:** read as it is. Never rewritten, never warned about.
- **Older app, newer file, or a key it does not know:** not applied, not even in part. An
  ignored key in a rules file could widen access. The project keeps its approved rules, and
  `status` shows `sekimore-vm update`, with the version that reads the file when the update
  check says so. An old app cannot know by itself which schema a new key belongs to.
- **A file moves to a newer schema** only when it starts using a newer key. `approve` shows the
  change to the file and the rule change together and asks once (journey 11). The file is
  written in the project folder; the person commits it.
- **Approvals** are bound to the project and to the rules' content. An app update does not
  touch them. Port names are outside the approval.
- **The host config** has its own format number. An update rewrites it in one step and keeps
  the previous file. Going back rewrites it the other way and says what, if anything, the older
  format cannot hold.

### Update

- One version covers everything the app owns: the app, the VM base image, the gateway image
  and its built-in rules, vfkit, gvproxy, and the app's layer in the containers (sshd,
  docker, the guest agent).
- **The app updates itself.** It downloads in the background and switches when no zone VM is running,
  or as a project starts. Running work is never interrupted: a running zone VM stays on its version
  until its own next start. `status` says `sekimore-vm 0.5.0 downloaded: used from the next up`, and
  afterwards `ls` shows which projects still run the older version.
- `sekimore-vm update` is for "now": one question, then what runs restarts (about 10 s each;
  ssh and VS Code reconnect). No question when nothing runs. Projects that were running are
  running again afterwards.
- `sekimore-vm config updates.auto off` leaves only the manual command.
- Nothing in a project is rewritten, and there is nothing to migrate per project. When a
  project file must move to a newer schema, `approve` shows the diff of that file and asks once.
- A version whose gateway fails its health check is dropped by the app itself: it stays on, or
  returns to, the version before, says so, and skips that version.
- `sekimore-vm update --rollback` returns to the kept previous version, after a question. Right
  after an automatic rollback it changes nothing and says so. `--to <version>` names an older
  one.
- After a step back by the person, automatic updates wait for a version newer than the one left.
- A project whose approved rules need the newer app is stopped by the step back and starts
  again by itself when the app is updated.

### Secrets

- Values live in the OS keychain. Not in a repo, not in the host config file, not in a VM.
- `config.yml` names a secret, the one host it may go to, the header, and the wire (`sandbox`,
  `trusted` or `both`). All four are part of what you approve, so an edited file cannot redirect
  a secret without you seeing it.
- The gateway adds the secret to matching requests on the way out. The sandbox zone never holds a
  secret. Neither does the trusted zone: "for the trusted" means the gateway uses it on the trusted
  wire only.
- A missing secret is asked for at `clone`, `approve`, `up` and `ssh` when a terminal is
  attached; with none, `status` shows it. It is never a separate chore, and it never blocks:
  skipping it starts the project all the same.
- A request that needs a missing secret fails at the gateway with `secret <name> not set on the
  host`, which the AI agent sees, and the host shows one notification.
- There is no unlock step. The OS keychain is unlocked by the login session. With an ad-hoc
  signed build macOS asks for keychain access again after each app update; a Developer ID
  build asks once.
- `status` and `secret ls` show names and whether they are set. No command prints a value.
- Removing a project deletes its own values, and shared values no other project names.

### One zone VM, two zones, one folder

- Each project has one zone VM. The sandbox zone and the trusted zone are two unprivileged
  containers in it, each with its own ssh name and its own wire through the gateway.
- Both zones see the same `/work`. There is no sync between zones: a change in one is in the
  other at once, a delete included.
- The folder `work` is kept in step between the zone VM and, optionally, a host folder
  (`<project>.folders.work`).
- A mass delete or rewrite pauses the sync to the host for that project until `approve` (apply)
  or `restore` (put the files back, in both zones).
- The trusted zone's container starts when you first connect to it. It uses the zone VM's
  memory and adds nothing to the memory limit.
- `suspend` saves the zone VM and frees its memory; `up`, `ssh` and `open` resume it. Nothing
  runs while it is suspended, so ssh sessions end. Nothing is suspended automatically.
- The trusted zone adds no defenses against AI-written code that the person runs there: git hooks,
  `.envrc` and VS Code tasks work as on the person's own machine, and `fsmonitor` is not disabled.
  What the person runs there runs with their own credentials.
- The sandbox's container follows the Dockerfile as written. The trusted zone follows the
  Dockerfile as approved.

### The trusted zone's rules

- The top-level rules in `config.yml` are the sandbox's. `trusted:` lists only what differs:
  `add:` and `remove:`. With no `trusted:` section the trusted zone has the sandbox's rules.
- The host config can do the same for one person: `sekimore-vm config <project>.trusted.add
  <domains>` and `<project>.trusted.remove`. It is your own file, so there is nothing to approve.
- The ceiling cuts all of it.
- `approve` shows a change under `trusted:` like any other rule change.
- `config --show-origin <project> trusted` marks each rule `sandbox (base)`, `project trusted +`,
  `project trusted -`, `host trusted +` or `host trusted -`.

### Credentials

Credentials never live in a zone VM, and only the trusted zone can ask for one.

| What | Who provides it | The person sees |
|---|---|---|
| Cloud credentials | a credential plugin of the gateway (sekimore-gw's plugin mechanism: a command sidecar, with its secrets from the gateway's store). Example: AWS STS GetScopedCredentials | a host prompt naming the project, the zone and the plugin |
| HTTP tokens | secrets, added by the gateway on the way out (above) | nothing |
| ssh keys | sekimore-vm forwards the host's ssh-agent into the trusted zone | optionally a confirmation on each use (`ssh-add -c`), or keys limited to named hosts (`ssh-add -h`) |
| Anything else | a plain pass-through of your own credentials, answered from the host, when nothing narrower exists | the host's own login prompt, if any |

- sekimore-vm itself knows no cloud. It carries the trusted zone's request to the gateway and
  shows the prompt; which plugins exist and what they may issue is the gateway's configuration.
- The sandbox gets no credential, no ssh-agent forwarding and no pass-through.
- A yes is not asked for again until what was issued expires or the project is halted.

### exec

- `sekimore-vm exec <project> -- <command>` runs in the sandbox's container, from the host or
  from the trusted zone. `-i` and `-t` mean what they mean for `docker exec`.
- From the trusted zone the path is trusted zone → host → sandbox zone. There is no path the other
  way: the sandbox zone has no such client and cannot reach the trusted zone.
- Only stdin and the arguments go along. No file, no environment variable and no credential of
  the trusted zone does.
- Output is cleaned of terminal control sequences that could spoof the prompt, set the title
  or write the clipboard (OSC 52). With `-t`, colours and cursor movement pass so that a shell
  works; title and clipboard writes are still removed. `--raw` passes everything, and only
  when asked.
- In the trusted zone the client offers `exec` and nothing else.

### Names and identity

- A project is its name on this computer: `a-z`, `0-9`, `-`. Not a path and not a URL.
- The same repo twice, two branches, or two repos with the same last name: the second `clone` is
  refused with the command that gives it its own name.
- Everything derived from the name is unique because the name is:

  | Thing | Sandbox zone | Trusted zone |
  |---|---|---|
  | ssh and VS Code host | `shop.sandbox` | `shop.trusted` |
  | Prompt | `shop.sandbox:/work$` | `shop.trusted:/work$` |
  | Service URL | `http://web.shop.localhost:8800/` | `http://web.shop.trusted.localhost:8800/` |

- The trusted zone's names are beside the sandbox zone's, not under them, so a cookie a page from the
  sandbox zone sets for `shop.localhost` is not sent to `shop.trusted.localhost`. Whether browsers
  also refuse a cookie for `localhost` itself is for Issue #5 to check. `sandbox` and `trusted` are reserved as project,
  service and port names.
- The **names proxy** is the app's one listener on the host (host config `[names]`, port 8800). It
  answers `*.localhost` and sends each name to the right zone VM, so a browser opens a service by
  name: `sekimore-vm open <project> [name]`.
- `sekimore-vm rename <project> <new-name>` keeps the disk, approvals, settings and secrets.
- A synced host folder that was moved: sync pauses, the zone VM is not affected, and `status`
  shows `sekimore-vm config <project>.folders.work <path>`.
- Secret names are per computer, across projects.

### ssh

`setup` adds one line at the top of `~/.ssh/config`, and the file it includes never changes
when projects come and go:

```
Host *.sandbox *.trusted
  ProxyCommand sekimore-vm ssh-proxy %n
  IdentityFile ~/.config/sekimore-vm/ssh/id_ed25519
  IdentitiesOnly yes
  UserKnownHostsFile ~/.config/sekimore-vm/ssh/known_hosts
  StrictHostKeyChecking yes
  ForwardAgent no
```

- Names are stable across restarts and updates, and unique across projects.
- The proxy command starts a stopped project, then connects.
- The app makes one client key per computer and one host key per zone, held on the host and
  given to the zone VM at start. A rebuilt zone VM has the same host key, so there is no warning.
- Host keys are in the app's own `known_hosts`. Checking stays strict; the person's
  `known_hosts` is not touched. `destroy` deletes the project's entry.
- `sekimore-vm code <project> [--zone trusted]` runs `code --remote ssh-remote+<host> /work`.

### Seeing every project

- `sekimore-vm status` answers "what needs me?": one line per project with its state, and only
  where something needs you, the command for it. A waiting update comes first.
- `sekimore-vm status <project>` answers "where am I and what next?" (see States).
- `sekimore-vm ls` lists running and suspended projects, like `docker ps`; `-a` adds the
  stopped ones. With `-v`:
  where it came from, the approval in effect, the environment, memory and CPUs.
- Disk: the zone VM's disk is a sparse file (`disk_file`, 100G; freed space returns to the
  host). What a project may use is its quota, `disk` (40G), raised with `config <project>.disk`
  at once, with no restart. Each zone's root may fill at most half of it, so one zone cannot fill
  it for the other. Growing the file itself is rare: `config <project>.disk_file` takes effect
  at the next start (`reload`) and is refused while suspended.
- `ls -v` shows used/quota per project (`4G/40G`); `inspect` splits it into the sandbox root,
  the trusted root, `/work` and the nested containers' storage, with the file size and the app's
  shared cache (images, the tuned image cache); `doctor` shows the app's total on this computer.
- `sekimore-vm inspect <project>` is all of it for one project, as JSON.
- No other command prints any of this.

## The journeys against the principles

| Journey | Steps | Easy to picture | Safe by default |
|---|---|---|---|
| 1 Install | 2 | one app, one download | no admin; one announced line in `~/.ssh/config` |
| 2 New project | 1 | a project is a name with its folder and zone VM | rules and Dockerfile shown before use; declined means no network; nothing written into the repo |
| 3 Get in | 1 | the name is the host | default lands where rights are fewest; the prompt says where |
| 4 Several projects | 1 each | one table | no hidden current project; nothing is stopped for you |
| 5 Change a rule | 1 | the file asks, you approve | the old rules run until you say yes; the ceiling holds |
| 6 Environment | 1 + 1 | Dockerfile, then compose | no session cut unasked; the trusted zone only runs what was reviewed |
| 7 Two zones | 0 | one zone VM, two zones, one `/work` | secrets stay in the gateway; nothing auto-runs; mass deletes pause the host sync |
| 8 Secrets | 1 | a name in the file, a value in the keychain | values never printed, never in a VM |
| 9 Newer config | 0 | one number | not applied in part |
| 10 Update | 0, or 1 for now | one version for everything; the app sees to it | never cuts running work unasked; project files untouched |
| 11 Teammates | 0 | one number | the file changes only with a shown diff |
| 12 Destroy | 1 | the name | type the name; unpushed work listed; no secret left |
| 13 Going back | 0 or 1 | the previous version is kept | going back always asks, and never two versions by accident |
| 14 exec | 1 | `docker exec`, into the sandbox | the sandbox's rights only; output cleaned; one direction |
| 15 Deploy | 1 (+2 once, for a plugin) | the trusted zone's rules are the sandbox's, plus and minus; the plugin is in the file, your values on your computer | no credential in a VM; the plugin's rules are approved; the host asks before anything is issued |
| 16 A known secret, new host | 1 + 1 | typed once; a new destination is its own question | an existing secret cannot go somewhere new on a quick `y` |
| 17 Left running | 0, 1 to suspend | `status` says how long; `ssh` resumes | nothing is suspended or stopped for you |

Install is two steps because the download is shown rather than hidden in the installer.
Journey 6 is the only other one above one step, and by design: the sandbox's environment and yours are
approved separately, so that what the AI agent wrote does not run with your rights unseen.

## Decided for now

- The project's files live in `.sekimore/`.
- `<project>.sandbox` is the sandbox zone, `<project>.trusted` the trusted zone.
- The app updates itself where no running work is cut; a manual update asks once.
- No secret value from the keychain enters any VM in the first version.
- The trusted zone's rules are written as a difference from the sandbox's (`trusted: add: / remove:`).
- A project has one zone VM with two zones, `sandbox` and `trusted`, as containers sharing
  `/work`. Sync is between the zone VM and the host only (decided 2026-12-22).
- Credentials never live in a VM. Cloud credentials come from a credential plugin of the
  gateway; sekimore-vm itself only forwards ssh-agent and offers a plain pass-through.
- Nothing the app ships is copied into a repo; a repo without `.sekimore/` runs on the app's
  defaults.
- A zone VM left running for days is named by `status`, one line per project, with the command
  that suspends it. It is never suspended or stopped automatically.
- `suspend` frees the memory at once; `up`, `ssh` and `open` resume (measured: save about
  0.7 s, resume about 1.5 s).
- A known secret is typed once. When a changed `config.yml` sends it to a new destination,
  `approve` marks it with a `!` line and asks a separate y/N for that item.
- Gateway plugins (for example AWS short-lived credentials): which plugin and its rules are in
  `.sekimore/config.yml` and need `approve`; each person's own values (keys, role names) are in
  the host config `~/.config/sekimore-vm/config.toml`.

## Open questions for a person

| # | Question | Options | Recommendation |
|---|---|---|---|
| 1 | A project whose approved rules the app cannot read (after a step back) | (a) it does not start; (b) it runs on its last approval the app can read | (a): (b) silently brings old rules back |
| 2 | The same secret name in two projects | (a) one shared value, with a per-project value on request; (b) always per project | (a): rotate once, and still a way out |
| 3 | One `approve` when several things wait (rules, the Dockerfile, a paused host sync after a mass delete) | (a) all shown, one question; (b) a mass delete gets its own question | (b): a delete should not ride along with a rule change. The mock shows (a) |
| 4 | Is `.git` in the shared `/work`, seen by both zones | (a) yes, with hooks as usual (the trusted zone adds no defenses); (b) no: the trusted zone fetches from the sandbox zone as a git remote | (a): a branch the AI agent made can be pushed by the person with no extra step. To a host folder: never |
| 5 | What `clone` fetches with, before any rule is approved | (a) the host fetches with the person's own git credentials and hands the repo to the zone VM; (b) the zone VM clones through the gateway with only the git host open | (a): nothing is open before the approval |

Smaller choices made in the mock, to overrule if wrong: `ssh` to a stopped project starts it;
`halt --all` exists next to Docker's `halt $(sekimore-vm ls -q)`;
every command names its project; a project that does not fit in memory is refused, nothing is
stopped for it; secrets are in the OS keychain; VS Code extensions come from the repo's own
`.vscode/extensions.json`; the trusted zone's service names sit beside the sandbox's
(`<svc>.<project>.trusted.localhost`); the trusted zone's difference is spelled `add:` / `remove:`
rather than `+` / `-` items, because `- - name` is a nested list in YAML and `- +name` reads
like one.

## The mock

- `svm_mock.py`: one file, Python standard library. State is one JSON file under
  `$SEKIMORE_VM_MOCK_HOME` (default: `sekimore-vm-mock` in the system temp folder). `demo` keeps
  its own state apart from the commands you type.
- This file is generated: `README.in.md` holds the text, and `make_readme.py` fills each
  `<<journey:first-last>>` mark with what the mock prints for those steps.
- Project files are held as data, not parsed: the standard library has no YAML reader. Change
  them with `mock edit`, look at them with `mock show <project>`.
- Sizes, times and identifiers are made up but stable, so the output is the same on every run.
- `test_mock.py` plays every `console` block of this file against the mock and compares the
  output line by line, checks that `demo` plays the same commands, and covers the cases the
  journeys skip (declined approval, the memory limit, removing the last user of a secret, a
  known secret sent somewhere new, a zone VM left running, suspend and resume, a disk nearly full, a plugin without its values, a host folder that moved, a version no released app reads).
