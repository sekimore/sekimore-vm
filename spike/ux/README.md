<!-- Generated: edit README.in.md, then run `python3 make_readme.py`. -->
# spike/ux: three products, many projects (Issue #18)

What a person types and sees with the three products: **Desk** (`sekimore`), which holds the
projects; **sekimore-vm**, the VM runtime under it; and **sekimore-gw**, the gateway that guards
the way out. Journeys first, then the rules they need, then the questions only a person can
decide. Nothing here runs a VM: `svm_mock.py` prints what each product would print.

```
alias sekimore='python3 spike/ux/svm_mock.py sekimore'
alias mock='python3 spike/ux/svm_mock.py mock'
python3 spike/ux/svm_mock.py demo     # every journey below, in order
python3 spike/ux/svm_mock.py reset    # then type the commands yourself
python3 spike/ux/test_mock.py
```

In the mock, type `mock ssh shop.sandbox` for `ssh shop.sandbox`, and `mock in shop <command>`
(or `mock in shop.trusted <command>`) for a command typed inside a zone. `mock ...` lines in the
journeys stand for something outside the products: the AI or a teammate editing a file, a
release being published.

## Three principles

Every choice below is judged by these, in this order when they pull apart.

1. **Easy to picture.** A small model a person can draw from memory.
2. **Few steps.** One command per intent. More than two needs a reason.
3. **Safe to operate.** The safe action is the default. The dangerous ones (running in the
   wrong zone, leaking a secret, approving something unseen, deleting work) are explicit and hard
   to do by accident.

## The picture

Desk holds the projects, has sekimore-vm make the rooms, and has sekimore-gw guard the way out.
The rooms and the way out are joined only by wires; neither knows the other.

```
 this computer                                                  owned by
 ┌────────────────────────────────────────────────────────────┐
 │ Desk (sekimore-desk): projects, approvals, sign-in, names  │  you install this one
 │   settings, approvals, keychain; the gateway settings kept │  you, on this computer
 │                                                            │
 │ sekimore-vm: project "shop" is one zone VM                 │
 │   ┌──────────────────────────────────────────────────────┐ │
 │   │ ┌─ sandbox zone ───────┐   ┌─ trusted zone ───────┐  │ │
 │   │ │ container            │   │ container            │  │ │  .sekimore/Dockerfile
 │   │ │  └ nested containers │   │  └ nested containers │  │ │  compose.yaml
 │   │ └──────────────────────┘   └──────────────────────┘  │ │
 │   │ /work: shared by both zones, no sync between them    │ │  folder `work`:
 │   └───────┬───────────────────────────┬──────────────────┘ │  kept in step with
 │      sandbox wire                trusted wire              │  the host, if you ask
 │   ┌───────┴───────────────────────────┴──────────────────┐ │
 │   │ sekimore-gw: a tenant per wire; approved rules,      │ │  .sekimore/config.yml
 │   │ secrets added on the way out, profiles               │ │
 │   └──────────────────────────┬───────────────────────────┘ │
 └─────────────────────────────┼──────────────────────────────┘
                              internet
```

Each project has **one zone VM**. Its two zones are containers in it that share `/work`: a file
deleted in one zone is gone in the other at once. A **folder** is kept in step between the zone VM
and, if you ask, the host. Everything a zone sends goes through the gateway, on its own wire, to
its own tenant. Only Desk calls the other two; they never call each other.

### What a person has to learn

| Concept | One line |
|---|---|
| **Desk** | One install, one version, one update. It brings sekimore-vm and sekimore-gw with it, and they move with it. Nothing of them is ever copied into a repo. Everyday commands are `sekimore`. |
| **Project** | A name on this computer. It has one **zone VM** with two **zones** in it, sandbox and trusted, each a container; both see the same `/work`. **Sandbox**: where the AI agent runs, fenced. **Trusted**: where your credentials are trusted to run. Trusted does not mean safe: the tools there may be the AI agent's choice. |
| **The project's files** | Only what is the project's own: `.sekimore/config.yml` (the destinations, base images, secrets and profiles it needs) and `.sekimore/Dockerfile` (its environment). They travel through git, so a teammate gets them with `git pull`. The AI can edit them, so they are requests. |
| **Approve** | Nothing the project asks for takes effect until you have seen it and said yes. One command, `sekimore approve <project>`, with two questions: the rules, then the Dockerfile. |
| **Settings and secrets** | Yours, on this computer, never in a repo and never in a zone: VM sizes, the ceiling, profiles, secret values. |

Five. Everything else follows from them or is looked up when needed: the schema number, the
ceiling, the two wires, and the two products under Desk.

### The three products

| Product | Command | Knows | Does not know |
|---|---|---|---|
| Desk | `sekimore-desk`, typed `sekimore desk ...` or just `sekimore ...` | projects; approvals and their records; sign-in shown to you; status; names (ssh, URLs); folders on the host | how a VM runs, how a rule is judged |
| VM runtime | `sekimore-vm`, typed `sekimore vm ...` | VMs, images, disks; containers, wires, folders and listeners inside them | projects, rules, secrets |
| Gateway | `sekimore-gw`, typed `sekimore gw ...` | tenants, rules, the secret store, profiles and sign-in, the record log | VMs, projects, zones |

- One entry command, `sekimore`, the way git and cargo work: `sekimore vm ...` runs `sekimore-vm`,
  `sekimore gw ...` runs `sekimore-gw`, `sekimore desk ...` runs `sekimore-desk`. Desk's commands
  also work without `desk` (`sekimore up shop` is `sekimore desk up shop`); `vm` and `gw` always
  need their word.
- Each product is its own binary and can be installed alone. A product that is not installed
  gives one line: `error: sekimore-vm is not installed`. `sekimore help` lists the installed
  products only.
- A person uses Desk. `sekimore vm` and `sekimore gw` are for using one of them alone, and for
  looking underneath Desk (journey 19).
- Inside a container the client is also called `sekimore` (`sekimore exec`). The host and the
  containers never share a PATH, so the two never meet.
- Under Desk, both only list and report. A change to a VM or a tenant Desk runs is refused with
  the `sekimore` command that makes it.
- Desk shows the gateway's questions and lines as its own: approvals, a missing secret, a
  sign-in. Every `status` line ends in a `sekimore` command.

### What Desk brings, what the project brings

In today's per-project tooling, the tool's template files are copied into every repo, so every
update is a manual, multi-step change per project. Here the line is drawn once:

| | Desk brings (changes with Desk's update) | The project brings (changes with git) |
|---|---|---|
| Network rules | the gateway's built-in rules: OS package mirrors and the like | `.sekimore/config.yml`: its own destinations, the base images it uses, where a secret may go, the profiles it needs |
| Environment | a layer put into every container at its start: sshd, the docker daemon. Also the default environment for a project without a Dockerfile | `.sekimore/Dockerfile`: the project's tools, with no line about the layer |
| The app under development | nothing | `compose.yaml` |

- **Rules in effect = the gateway's built-in rules + the project's approved `config.yml`, cut by
  your ceiling.** `sekimore config --show-origin` names the source of every rule.
- **The layer is put in at each container start**, read-only, as static binaries in one folder
  (`/opt/sekimore`). It is never part of a build, so it needs no package manager and no
  particular libc on the base, and an update never asks for an edit to the Dockerfile.
  *Later spike item: confirm this on Debian, Alpine and a distroless base, the docker daemon
  included.*
- A repo with no `.sekimore/` gets no file written into it. It runs on what Desk brings.
- No shared-policy subscription and no organisation-wide rules here. Company-wide ceilings and
  central approval are Desk Team, out of scope for this mock.

### Which file controls what

| Layer | Owner | Lives in | A change takes effect |
|---|---|---|---|
| Built-in rules, the container's layer | Desk's bundle | Desk | with Desk's update |
| Zone VM size per project, folders | Desk | this computer | memory, cpus, the disk file: one `reload`. The rest, the disk quota included: at once |
| Memory limit, VM defaults | sekimore-vm | this computer | at the next start |
| Ceiling, trusted extras, profiles (role) | gateway settings, kept by Desk | this computer | at once |
| Secret values | keychain | this computer | at the next request |
| Destinations, base images, secret destinations, profiles | `.sekimore/config.yml` | repo | after `approve`, at once, no restart |
| Port names (`ports:`) | `.sekimore/config.yml` | repo | at once, no approval: a name cannot widen access |
| Container | `.sekimore/Dockerfile` | repo | sandbox zone: built in the background, used from the next `reload`. Trusted zone: after `approve` |
| The app under development | `compose.yaml` | repo | `docker compose up` inside the container. Desk does nothing |

Nothing is written twice:

- A compose service's published port becomes a URL by its service name. `ports:` in
  `config.yml` is only for listeners that have no compose service, or to rename one.
- No image name, tag or version of Desk's own parts appears in any project file.
- A VM's size is in the settings only. A secret's value is in the keychain only.
- There is no `devcontainer.json`. The container is built from the Dockerfile and reached over ssh.

## The commands

The verbs and the output are the ones people already know from git, Vagrant and Docker.

| `sekimore` command | From | Does |
|---|---|---|
| `clone <git-url> [name] [-b branch]` | git | a project from a repo: clone, show its requests, bring it up |
| `init <name>` / `init <folder> [name]` | git | a new empty project, or one from a folder on the host |
| `status [project]` | git | every project and its state, with a pointer only where it needs you; for one project, where it is and the command for each next step |
| `approve <project>` | git (`diff`, then a question) | the rules as a diff and `approve the rules? [y/N]`, then the Dockerfile and its own question. Answering `n` is the way to just look |
| `sync <project>` / `restore <project>` | git | after a mass delete or rewrite: send it on to the host folder after a question, or put the files back |
| `config <key> [value]`, `config --list` | git | read or write a setting; silent on write |
| `config --show-origin <project> [key]` | git | every value in effect with the place it comes from |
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
| `login <profile>` | | sign in for a profile: prints the page, then opens it in the browser |
| `rename <project> <new-name>` | Docker | |
| `code <project> [--zone Z]`, `open <project> [name] [--zone Z]` | | VS Code over Remote-SSH; the browser. Thin: Desk only names the host or the URL |
| `setup`, `doctor`, `update`, `version` | | Desk itself, with the two products it runs |

Rules and the environment are edited in the files, so the CLI is rarely used for editing, and
`sekimore help` lists only the everyday commands, grouped the way `git help` does, one per line.
`help --all` lists the rest.

`sekimore vm` and `sekimore gw` have their own short lists (`sekimore vm help`): look commands (`status`,
`ls`, `container ls`, `tenant ls`, `log`, `doctor`, `version`), and changes that apply only to
what Desk does not run.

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
- **No secret value is ever printed**, by any command.
- **A question only where there is a decision**: an approval, restarting running projects,
  going back a version, destroying, a mass delete reaching the host.
- **Do the obvious next step instead of naming it.** `ssh`, `code`, `up` and `exec` resume a
  suspended project or start a stopped one, and `open` resumes one; `clone` asks the approval inline; a
  missing secret is asked for where it is needed. A `hint:` is for what Desk cannot decide.
  One exception, on purpose: a sign-in page opens only when you type `sekimore login`.
- **Anything printed once can be found again** with `status <project>`: how to get in, the
  URLs, and every `hint:` that still applies.

## States

A project moves through a few states. `sekimore status <project>` always says which one it is in and,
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
| (none) | `clone`, `init` | `no projects: sekimore clone <git-url>` (bare `status`) |
| running | work; `suspend`, `halt` | `ssh shop.sandbox \| ssh shop.trusted \| sekimore code shop`, and `open: <url>` for each listener |
| suspended | `ssh`, `code`, `exec`, `open` or `up` resume it in about 1.5 s | `resume: ssh shop.sandbox \| sekimore up shop` |
| stopped | `ssh`, `code`, `exec` or `up` start it | `start: ssh shop.sandbox \| sekimore up shop` |
| (gone) | | `error: shop: no such project`, `hint: sekimore ls -a` |

Conditions on top of a state, each one line in `status <project>` only while it holds. The
gateway's lines come first; Desk shows them with its own commands:

| Condition | Line |
|---|---|
| rules not approved: no network | `config.yml not approved: no network: sekimore approve shop` |
| `config.yml` or the Dockerfile changed | `config.yml changed, Dockerfile changed (trusted zone): sekimore approve shop` |
| `config.yml` has a key nothing reads | `config.yml has an unknown key (frobnicate): nothing applied` |
| a secret missing | `secret npm_token missing: sekimore secret set npm_token` |
| a profile cannot issue | `profile bedrock: not signed in: sekimore login bedrock` (or `no role`, `sign-in expired`) |
| a new Dockerfile built, settings changed | `new Dockerfile built: sekimore reload shop` |
| a mass delete paused the sync to the host | `sync to the host paused, 412 files deleted: sekimore restore shop` |
| the host folder moved | `host folder is gone: sekimore config shop.folders.work <path>` |
| running for days | `zone VM running 9 days: sekimore suspend shop` |
| disk quota at 85% or more, or a zone's root at its half of it | `disk 34G/40G: sekimore config shop.disk 60G` (at once, no restart) |
| an update waits (any project) | `sekimore-desk 0.5.0 is out: sekimore update` |

Bare `status` is one line per project: its state, and only when something needs you the one
line above, or `2 things: sekimore status shop`.

## Commands and lines per journey

What the person types (`mock` lines excluded) and how many lines the products print, now and before
the one-zone-VM change. A journey that got longer is marked.

| Journey | Typed | Lines | Before | |
|---|---|---|---|---|
| 1. Install | 2 | 29 | 2 / 11 | longer |
| 2. New project | 3 | 23 | 3 / 22 | longer |
| 3. Get in | 5 | 6 | 4 / 4 | longer |
| 4. Several projects at once | 8 | 57 | 8 / 53 | longer |
| 5. Change a rule | 5 | 34 | 5 / 31 | longer |
| 6. The environment | 6 | 17 | 6 / 18 |  |
| 7. Two zones per project | 10 | 18 | 10 / 22 |  |
| 8. Secrets | 4 | 9 | 4 / 9 |  |
| 9. A project config written for a newer Desk | 2 | 11 | 2 / 8 | longer |
| 10. Desk updates itself | 4 | 14 | 4 / 14 |  |
| 11. Teammates on older and newer versions, same repo | 1 | 7 | 1 / 7 |  |
| 12. Destroy a project, halt everything, rename | 4 | 6 | 4 / 6 |  |
| 13. An update that breaks, and going back | 7 | 17 | 7 / 17 |  |
| 14. Run something in the sandbox | 5 | 6 | 5 / 6 |  |
| 15. Deploy from the trusted zone | 9 | 20 | 9 / 18 | longer |
| 16. The AI agent points a known secret at a new host | 2 | 17 | 2 / 17 |  |
| 17. A zone VM left running for days, suspend | 8 | 20 | 4 / 6 | longer |
| 18. Sign-in | 7 | 17 | new |  |
| 19. Underneath | 6 | 25 | new |  |

- 1: `help` is grouped and one command per line, like `git help`.
- 2, 4: `approve` asks the rules and the Dockerfile separately, so a clone asks twice.
- 3: `status shop` is shown for coming back later; the journey itself needs no more.
- 4, 5, 9: `status` is one line per project, stopped ones included.
- 15: a profile replaces the plugin's per-person keys; `sekimore login` is one more step, once.
- 17: `suspend`, a resume by `ssh`, and a session that ended are new steps.

## Journeys

Steps count what the person types. `mock` lines are not steps.

### 1. Install

**Steps: 2** (install, first run). No admin rights at any point.

- One signed installer from the release page, for macOS (Apple silicon) and Windows x64. It
  holds Desk, sekimore-vm and sekimore-gw; nothing else is installed or kept current separately.
- Desk updates itself (journey 10). There is no package-manager channel for now.
- vfkit and gvproxy (on macOS) are inside sekimore-vm's part of the package, with its version.

```console
$ sekimore setup
==> sekimore: fetching the guest image and the gateway image (423 MB)
==> sekimore: adding to ~/.ssh/config: Include ~/.config/sekimore-desk/ssh_config
```

- The two images are the only large download.
- The ssh line is added once and announced. The file it includes is Desk's; the person's own
  entries are never edited.
- `sekimore doctor` lists the checks, one line for each product it runs with.
- `help` shows the handful of commands that cover a normal day:

```console
$ sekimore help
usage: sekimore <command> [-v]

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
   approve <project>                         see and approve the rules, then the Dockerfile

project lifecycle
   up <project> ...                          start, or resume
   suspend <project> ...                     save and free its memory
   halt <project> ... | --all                stop

products
   desk <command>                            Desk; its commands work without `desk` too
   vm <command>                              the VM runtime (sekimore-vm)
   gw <command>                              the gateway (sekimore-gw)

'sekimore help --all' lists every command.
```
- Skipping `setup` is fine: the first `clone` or `init` runs it.

### 2. New project

**Steps: 1** (`clone` or `init`) from a URL, a folder or a name to "ssh in / VS Code open". The approval and the
secret prompt are inline.

A teammate's repo that already has both files:

```console
$ sekimore clone git@git.example.com:team/shop.git
==> shop: cloning
--- /dev/null
+++ shop: .sekimore/config.yml
+image   debian:13
+allow   github.com
+allow   registry.npmjs.org
+trusted add *.cloud.example.com
+trusted remove registry.npmjs.org
+secret  npm_token -> registry.npmjs.org (sandbox)
approve the rules? [y/N] y
--- /dev/null
+++ shop: .sekimore/Dockerfile
+FROM debian:13
+RUN apt-get update && apt-get install -y git nodejs npm
approve the Dockerfile for the trusted zone? [y/N] y
secret npm_token (Enter to skip):
==> shop: building
==> shop: up (ssh shop.sandbox)
```

- Only the project's own rules are in the file and on screen. The built-in rules and the
  layer put into the container are not the project's to carry.
- The rules are shown and asked first. The AI agent can edit `config.yml`, so the file is a
  request, here and at every later change.
- The Dockerfile is shown and asked next, on its own: the trusted zone, where you have more
  rights, is built only from a Dockerfile you have seen (Issue #9). A no to one keeps the other.
- A secret this computer already has gets a `!` line, and a question of its own, when this
  project would send it somewhere no approved rule does (journey 16).
- A secret the repo names and this computer lacks is asked for on the spot. Enter skips it;
  `status` then keeps showing the one command that fixes it.

A repo that has neither file, and a brand-new project (`sekimore init <folder>` works the
same way for a folder on the host):

```console
$ sekimore clone git@git.example.com:team/tool.git
==> tool: cloning
==> tool: building
==> tool: up (ssh tool.sandbox)
$ sekimore init notes
==> notes: building
==> notes: up (ssh notes.sandbox)
```

- Nothing is written into the repo, and there is nothing to approve: the project runs on the
  default environment and the built-in rules until it adds a file of its own.

### 3. Get in: ssh and VS Code

**Steps: 1.**

```console
$ ssh shop.sandbox
shop.sandbox:/work$
$ sekimore code shop
```

- `ssh <project>.sandbox` lands in the sandbox's container, not in the zone VM around it.
  `ssh <project>.trusted` lands in the trusted zone. Same names for VS Code Remote-SSH.
- The prompt says where you are (`shop.sandbox`, `shop.trusted`), and so does the VS Code window
  title. `sekimore ssh shop [--zone trusted]` is the same thing spelled Vagrant's way.
- The zone VM itself is entered only to debug: `sekimore vm debug shell <vm>`. It has no ssh
  name, so nobody ends up there by habit.

A stopped project starts when you connect:

```console
$ sekimore halt shop
shop
$ ssh shop.sandbox
==> shop: starting
shop.sandbox:/work$
```

`status <project>` says how to get in, any time later:

```console
$ sekimore status shop
shop: running
  ssh shop.sandbox | ssh shop.trusted | sekimore code shop
```

- `sekimore ssh shop [--zone trusted]` needs no ssh config line, for a terminal where it is missing.

### 4. Several projects at once

**Steps: 1 per project.** There is no "current project": every command names its project, so a
command in the wrong terminal cannot hit the wrong one.

```console
$ sekimore clone git@git.example.com:team/blog.git
==> blog: cloning
--- /dev/null
+++ blog: .sekimore/config.yml
+image   debian:13
+allow   github.com
+allow   registry.npmjs.org
+trusted add deploy.example.com
+secret  deploy_token -> deploy.example.com (trusted)
+secret  npm_token -> registry.npmjs.org (sandbox)
approve the rules? [y/N] y
--- /dev/null
+++ blog: .sekimore/Dockerfile
+FROM debian:13
+RUN apt-get update && apt-get install -y git hugo
approve the Dockerfile for the trusted zone? [y/N] y
secret deploy_token (Enter to skip):
hint: sekimore secret set deploy_token
error: blog: not enough memory (3G free, needs 4G)
hint: sekimore halt <project>
$ sekimore halt tool notes
tool
notes
$ sekimore up blog
secret deploy_token (Enter to skip):
==> blog: building
blog
$ sekimore status
blog   running  secret deploy_token missing: sekimore secret set deploy_token
notes  stopped
shop   running
tool   stopped
```

- All running zone VMs together stay under sekimore-vm's `limits.memory`, one per project. A
  project that does not fit is not started, and nothing else is stopped for you. This is the one
  place memory is mentioned unasked: it is the cause.
- A missing secret never stops a project. `up` offers the prompt when a terminal is attached;
  Enter skips it, the project starts anyway, and `status` keeps showing it. Only the requests
  that need the secret fail (journey 7).
- CPUs are shared, not reserved: a zone VM uses at most its `cpus`, and a busy one slows the others.

The same repo twice (a second branch, a second copy) is a second project with its own name,
zone VM, folder and approvals:

```console
$ sekimore clone git@git.example.com:team/shop.git
error: shop: already a project here
hint: sekimore clone git@git.example.com:team/shop.git shop-2
$ sekimore clone git@git.example.com:team/shop.git shop-fix -b fix
==> shop-fix: cloning
--- /dev/null
+++ shop-fix: .sekimore/config.yml
+image   debian:13
+allow   github.com
+allow   registry.npmjs.org
+trusted add *.cloud.example.com
+trusted remove registry.npmjs.org
+secret  npm_token -> registry.npmjs.org (sandbox)
approve the rules? [y/N] y
--- /dev/null
+++ shop-fix: .sekimore/Dockerfile
+FROM debian:13
+RUN apt-get update && apt-get install -y git nodejs npm
approve the Dockerfile for the trusted zone? [y/N] y
==> shop-fix: building
==> shop-fix: up (ssh shop-fix.sandbox)
```

The list, when asked for, and with `-a -v` everything about every project:

```console
$ sekimore ls
NAME      STATUS
blog      running
shop      running
shop-fix  running
$ sekimore ls -a -v
NAME      STATUS   FROM             ENV                 MEMORY  CPUS  DISK
blog      running  team/blog @main  Dockerfile 0b35aaf  4G      2     4G/40G
notes     stopped  (new here)       default             4G      2     4G/40G
shop      running  team/shop @main  Dockerfile 99406e6  4G      2     4G/40G
shop-fix  running  team/shop @fix   Dockerfile 99406e6  4G      2     4G/40G
tool      stopped  team/tool @main  default             4G      2     4G/40G
```

### 5. Change a rule

**Steps: 1** (`approve`). The edit itself is made by the AI, or by you in the editor.

```console
$ mock edit shop --allow api.example.com
(mock) shop: .sekimore/config.yml: + allow_domains: api.example.com
$ sekimore status
blog      running  secret deploy_token missing: sekimore secret set deploy_token
notes     stopped
shop      running  config.yml changed: sekimore approve shop
shop-fix  running
tool      stopped
$ sekimore approve shop
--- shop: approved baf3c39
+++ shop: .sekimore/config.yml
+allow   api.example.com
approve the rules? [y/N] y
```

Where a value comes from:

```console
$ sekimore config --show-origin shop
sekimore-gw:0.5.0                     allow=deb.debian.org
project:.sekimore/config.yml@52c23e1  image=debian:13
project:.sekimore/config.yml@52c23e1  allow=github.com
project:.sekimore/config.yml@52c23e1  allow=registry.npmjs.org
project:.sekimore/config.yml@52c23e1  allow=api.example.com
sandbox (base)                        trusted.allow=github.com
project trusted -                     trusted.allow=registry.npmjs.org (removed)
sandbox (base)                        trusted.allow=api.example.com
project trusted +                     trusted.allow=*.cloud.example.com
project:.sekimore/config.yml@52c23e1  secret.npm_token.to=registry.npmjs.org (sandbox)
keychain                              secret.npm_token=(set, shared)
project:.sekimore/config.yml          port.admin=9000
project:.sekimore/Dockerfile          environment=99406e6
sekimore-vm:0.1.0                     environment.layer=sshd, docker
sekimore-vm:[defaults]                memory=4G
sekimore-vm:[defaults]                cpus=2
sekimore-vm:[defaults]                disk=40G
sekimore-vm:[defaults]                disk_file=100G
```

The ceiling is your last word. A project file cannot open what it denies:

```console
$ sekimore config ceiling.deny_domains gist.github.com
$ mock edit blog --allow gist.github.com
(mock) blog: .sekimore/config.yml: + allow_domains: gist.github.com
$ sekimore approve blog
--- blog: approved 3ab9854
+++ blog: .sekimore/config.yml
+allow   gist.github.com
warning: gist.github.com stays blocked by your ceiling
approve the rules? [y/N] y
```

### 6. The environment: Dockerfile and compose

**Steps: 1 for the sandbox zone** (`reload`, when you choose), **1 more for the trusted zone**
(`approve`). Nobody runs a "rebuild".

```console
$ mock edit shop --dockerfile RUN apt-get install -y ripgrep
(mock) shop: .sekimore/Dockerfile: + RUN apt-get install -y ripgrep
$ sekimore status
blog      running  secret deploy_token missing: sekimore secret set deploy_token
notes     stopped
shop      running  2 things: sekimore status shop
shop-fix  running
tool      stopped
$ sekimore reload shop
==> shop: building
shop
$ sekimore approve shop
--- shop: approved 99406e6 (trusted zone)
+++ shop: .sekimore/Dockerfile
+RUN apt-get install -y ripgrep
approve the Dockerfile for the trusted zone? [y/N] y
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
$ sekimore port shop
NAME  ZONE     URL
web   sandbox  http://web.shop.localhost:8800/
$ sekimore open shop web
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
$ mock ai-work blog
(mock) blog: the AI agent built the site into public/ on branch release
blog.sandbox:/work$ curl -sI https://deploy.example.com/
curl: (56) CONNECT tunnel failed, response 403
sekimore-gw: deploy.example.com is allowed from blog.trusted only
$ ssh blog.trusted
blog.trusted:/work$
blog.trusted:/work$ git commit -m release
[release 4b1e7c2] release
```

- The sandbox zone cannot reach the deploy host; the trusted zone can.
- The gateway's messages name the tenant (`blog.trusted`), the name Desk gave it.
- The trusted zone adds no defenses against code the AI agent wrote: git hooks and `.envrc` run
  as they would on the person's own machine. The person runs it with their own credentials.

A request that needs a secret this computer does not have fails at the gateway with a message
the caller sees, the AI agent included, and the host gets one notice. Setting the secret
is the whole fix; nothing restarts:

```console
blog.trusted:/work$ curl -sI https://deploy.example.com/
curl: (56) CONNECT tunnel failed, response 403
sekimore-gw: secret deploy_token not set
(mock) host notice: blog: secret deploy_token missing: sekimore secret set deploy_token
$ sekimore secret set deploy_token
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
$ sekimore port blog
NAME  ZONE     URL
web   trusted  http://web.blog.trusted.localhost:8800/
```

A mass delete is in both zones at once. It does not reach the host folder on its own. It is a
question of its own, never part of an approval: `sync` sends it on after a yes, `restore` puts
the files back:

```console
$ mock mass-delete blog
(mock) blog: the AI agent ran `rm -rf src/` (412 files)
$ sekimore sync blog
delete src/ (412 files) in the host folder too? [y/N] n
hint: sekimore restore blog
$ sekimore restore blog
blog: restored src/ (412 files)
```

| Step in a handoff | Explicit? |
|---|---|
| AI agent writes files, a branch, a build | no: both zones see the same `/work` |
| Person edits, commits, hands back | no: the same |
| AI agent changes `config.yml` | yes: `approve`, the rules question |
| AI agent changes the Dockerfile, for the trusted zone | yes: `approve`, the Dockerfile question |
| Many files deleted or rewritten at once | yes: `sync`, or `restore` |

### 8. Secrets

**Steps: 0 to set**: a missing secret is asked for where it is needed (`clone`, `approve`,
`up`, `ssh`). **1** to rotate.

```console
$ sekimore secret ls
NAME          SET  USED BY
deploy_token  yes  blog
npm_token     yes  blog, shop, shop-fix
$ sekimore secret set npm_token
value:
$ sekimore secret set npm_token --project blog
value:
$ sekimore config --show-origin blog secret
project:.sekimore/config.yml@1134096  secret.deploy_token.to=deploy.example.com (trusted)
project:.sekimore/config.yml@1134096  secret.npm_token.to=registry.npmjs.org (sandbox)
keychain                              secret.deploy_token=(set, shared)
keychain                              secret.npm_token=(set, own)
```

- A project file names a secret and says where the gateway may send it. It never holds a value.
- One name is one value on this computer, shared by every project that names it: rotate once.
  A project can have its own value under the same name with `--project`.
- A teammate who lacks a secret sees it in `clone` (journey 2) and in `status` (journey 4), by
  name, with the command that sets it. A value is never printed by any command.
- The secret store is the gateway's; the values sit in the OS keychain, which Desk lends it.
  `sekimore secret` is the gateway's store, passed through.

### 9. A project config written for a newer Desk

**Steps: 0.** A teammate on a newer Desk pushed a file this one cannot read. Meanwhile Desk
has already fetched the newer version by itself:

```console
$ mock edit shop-fix --allow-url https://api.example.com/v1/
(mock) shop-fix: .sekimore/config.yml: + allow_urls: https://api.example.com/v1/
$ mock edit shop-fix --schema 2
(mock) shop-fix: .sekimore/config.yml: schema: 2
$ mock release 0.5.0
(mock) sekimore-desk 0.5.0 is published
$ sekimore status
sekimore-desk 0.5.0 downloaded: used from the next up
blog      running
notes     stopped
shop      running
shop-fix  running  config.yml needs a newer gateway: sekimore update
tool      stopped
$ sekimore approve shop-fix
error: shop-fix: .sekimore/config.yml needs a newer gateway
hint: sekimore update
```

The project keeps running on the rules approved before. The new file is not applied in part.

### 10. Desk updates itself

**Steps: 0.** Nobody has to remember to update. Desk downloads a new version in the
background, with the sekimore-vm and sekimore-gw it is bundled with, and switches where no
running work is cut: when nothing runs, or as a project starts. `status` says so until then
(journey 9). There is one version to see and one update, Desk's.

```console
$ sekimore reload shop-fix
==> sekimore: updated itself, 0.4.0 -> 0.5.0
shop-fix
$ sekimore ls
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
$ sekimore approve shop-fix
--- shop-fix: approved baf3c39
+++ shop-fix: .sekimore/config.yml
+schema  2
+allow   https://api.example.com/v1/ (URL prefix)
warning: teammates need sekimore-desk 0.5.0 or newer
approve the rules? [y/N] y
```

**Steps: 1** for "now": `sekimore update` moves what still runs the older version, after one
question. With nothing running it does not ask.

```console
$ sekimore update
restart 2 running projects now? [y/N] y
restarted blog, shop
```

`sekimore config updates.auto off` turns the automatic part off; `status` then shows the new
version with `sekimore update`. `sekimore vm update` and `sekimore gw update` only point at it.

### 11. Teammates on older and newer versions, same repo

**Steps: 0** while nobody uses a newer feature. Desk never rewrites `config.yml` on its own,
so a newer Desk leaves a file every older teammate can still read.

| Teammate's Desk | File in the repo | What they see |
|---|---|---|
| newer | older schema | Works. No warning, no rewrite |
| older | newer schema | Journey 9: keeps the approved rules, `status` says `sekimore update` |

The first use of a newer feature is the one moment the file's schema moves. `approve` shows the
change to the file and asks once:

```console
$ mock edit shop --allow-url https://api.example.com/v2/
(mock) shop: .sekimore/config.yml: + allow_urls: https://api.example.com/v2/
$ sekimore approve shop
--- shop: approved 52c23e1
+++ shop: .sekimore/config.yml
+schema  2
+allow   https://api.example.com/v2/ (URL prefix)
warning: .sekimore/config.yml will be rewritten to schema 2; teammates need sekimore-desk 0.5.0 or newer
write the file and approve the rules? [y/N] y
```

### 12. Destroy a project, halt everything, rename

**Steps: 1 each.**

```console
$ sekimore destroy blog
warning: blog: 1 changed file not pushed
type the project name to destroy it: blog
$ sekimore secret ls
NAME       SET  USED BY
npm_token  yes  shop, shop-fix
```

- Destroying deletes the work folder inside the zone VM, so the command warns about what was not
  pushed and wants the project's name typed, not `y`.
- No secret is left behind: the project's own values go, and a shared value goes when no other
  project names it.

```console
$ sekimore halt --all
shop
shop-fix
$ sekimore rename shop-fix shop2
```

### 13. An update that breaks, and going back

**Steps: 0** when a new version cannot start: Desk goes back by itself.

```console
$ sekimore up shop
shop
$ mock release 0.5.1
(mock) sekimore-desk 0.5.1 is published
$ mock break 0.5.1
(mock) the gateway of 0.5.1 will fail to start
$ sekimore update
restart 1 running project now? [y/N] y
error: 0.5.1 failed its health check; back on 0.5.0
```

Asking for a rollback after that does not go one more version down. It says what already
happened:

```console
$ sekimore update --rollback
already back on 0.5.0 (0.5.1 failed its health check)
hint: sekimore update --to 0.4.0
```

**Steps: 1** to go back by choice, always after a question. A project whose approved rules need
the newer version does not run on the older one: not on a partial reading of them, and not on an
older approval.

```console
$ sekimore update --to 0.4.0
shop, shop2 cannot run on 0.4.0. go back to 0.4.0? [y/N] y
back on 0.4.0; stopped shop
$ sekimore up shop
error: shop: its approved rules need a newer sekimore-desk
hint: sekimore update
```

Updating again needs no question, since nothing runs, and starts what the step back had stopped:

```console
$ sekimore update
updated to 0.5.0; started shop
$ sekimore ls -a
NAME   STATUS
notes  stopped
shop   running
shop2  stopped
tool   stopped
```

### 14. Run something in the sandbox

**Steps: 1**, from the host or from inside the trusted zone, the way `docker exec` works.

```console
$ sekimore exec shop -- npm test
12 passing
```

Inside the trusted zone the client is `sekimore` (the name of today's in-container client), with
`exec` and nothing else. It reaches Desk through the VM's request channel, and Desk relays into
the sandbox zone's container:

```console
$ ssh shop.trusted
shop.trusted:/work$
shop.trusted:/work$ sekimore exec shop -- npm test
12 passing
shop.trusted:/work$ sekimore exec shop -- cat release-notes.txt
Release 1.2: faster checkout
warning: removed 2 control sequences from the sandbox's output (--raw keeps them)
shop.trusted:/work$ sekimore exec -it shop -- bash
shop.sandbox:/work$
```

- The command runs with the sandbox's rights and under the sandbox's network rules, not yours.
- The output comes from the sandbox. Sequences that could set the window title, write the
  clipboard or redraw a fake prompt are removed, and the client says so. `--raw` keeps them.
- With `-it` the prompt is the sandbox's, `shop.sandbox`, as with `ssh shop.sandbox`.

### 15. Deploy from the trusted zone

**Steps: 1**, the answer to one prompt on the host (a profile adds one `approve`, one `config`
and one `login` per person, once). The trusted zone's rules are the sandbox's rules plus and
minus a few lines, written in the same file:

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
the gateway settings Desk keeps, and `--show-origin` marks where each rule of the trusted zone
comes from:

```console
$ sekimore config shop.trusted.add status.example.com
$ sekimore config --show-origin shop trusted
sandbox (base)     trusted.allow=github.com
project trusted -  trusted.allow=registry.npmjs.org (removed)
sandbox (base)     trusted.allow=api.example.com
project trusted +  trusted.allow=*.cloud.example.com
own trusted +      trusted.allow=status.example.com
```

Cloud credentials are not Desk's business. The gateway issues them for a **profile** (here AWS
short-lived credentials), only to the zone the profile names, after you say yes on the host.
The split is the one every setting follows:

- **Which profile, its zone and what it may do are in `.sekimore/config.yml`.** Shared through
  git. Adding or changing one is a rule change: it waits for `approve`, like a new domain.
- **Your own values are in the gateway settings**: the role, and how you sign in. Never in the
  repo. Until they are set the profile issues nothing, and says what is missing.

```yaml
profiles:
  dev-a:
    provider: aws
    zone: trusted
    allow: "s3:PutObject on shop-site/*"
```

The provider adds the sign-in host it uses, and the approval shows it. `sekimore login` opens a
page only on that host.

```console
$ mock edit shop --profile dev-a
(mock) shop: .sekimore/config.yml: + profiles: dev-a
$ sekimore approve shop
--- shop: approved 7e83e1a
+++ shop: .sekimore/config.yml
+profile dev-a (aws, trusted, sign-in example.awsapps.com): s3:PutObject on shop-site/*
approve the rules? [y/N] y
shop.trusted:/work$ ./deploy.sh
deploy.sh: no credentials
sekimore-gw: profile dev-a: no role
(mock) host notice: shop: profile dev-a: no role: sekimore config profiles.dev-a.role <arn>
```

The request failed where the caller sees it, and the host got one notice. Setting the role and
signing in is the fix. `sekimore login` prints the sign-in page, then opens it:

```console
$ sekimore config profiles.dev-a.role arn:aws:iam::111122223333:role/shop-deploy
$ sekimore login dev-a
https://example.awsapps.com/start/#/device?user_code=WDQB-XLRT
(mock) browser opened
$ sekimore config --show-origin shop profile
project:.sekimore/config.yml@714b393  profile.dev-a=trusted: s3:PutObject on shop-site/*
gateway settings [profiles.dev-a]     profile.dev-a.role=arn:aws:iam::111122223333:role/shop-deploy
```

```console
shop.sandbox:/work$ ./deploy.sh
deploy.sh: no credentials
shop.trusted:/work$ ./deploy.sh
(mock) host prompt: shop.trusted asks for profile dev-a (role arn:aws:iam::111122223333:role/shop-deploy): allow? [y/N] y
deploy.sh: deployed
```

- What is issued is short-lived, handed to the process that asked, and not written in the zone VM.
- The prompt names the tenant (`shop.trusted`), the profile and the role.
- The source credential stays in the gateway's store, as with any secret.
- The sandbox gets nothing from a profile meant for the trusted zone, whatever the file says.

### 16. The AI agent points a known secret at a new host

**Steps: 1 more question**, only when it matters. A secret is typed once. When `config.yml`
sends one this computer already has to a destination no approved rule sends it to, `approve`
marks it with a `!` line and asks about that item on its own, even if the rest of the diff
is fine and even with `--yes`. Declining leaves the old rules running and approves nothing.

```console
$ mock edit shop --secret-to npm_token=api.example.net
(mock) shop: .sekimore/config.yml: secrets: npm_token: to: api.example.net
$ sekimore approve shop
--- shop: approved 714b393
+++ shop: .sekimore/config.yml
-secret  npm_token -> registry.npmjs.org (sandbox)
+allow   api.example.net
+secret  npm_token -> api.example.net (sandbox)
!secret npm_token sent to a NEW destination: api.example.net
approve the rules? [y/N] y
send npm_token to api.example.net? [y/N] n
$ sekimore approve shop
--- shop: approved 714b393
+++ shop: .sekimore/config.yml
-secret  npm_token -> registry.npmjs.org (sandbox)
+allow   api.example.net
+secret  npm_token -> api.example.net (sandbox)
!secret npm_token sent to a NEW destination: api.example.net
approve the rules? [y/N] y
send npm_token to api.example.net? [y/N] y
```

- No retyping: the value stays in the keychain, bound to the destinations you approved.
- Only a known secret is marked. A secret this computer lacks is asked for after the approval, as before.

### 17. A zone VM left running for days, suspend

**Steps: 0** to be told, **1** to suspend. `status` names a zone VM that has run for 3 days or
more, one line per project, with the command that suspends it. Nothing is suspended for you.

```console
$ sekimore status
notes  stopped
shop   running
shop2  stopped
tool   stopped
$ mock wait 9
(mock) 9 days later
$ sekimore status shop
shop: running
  ssh shop.sandbox | ssh shop.trusted | sekimore code shop
  profile dev-a: sign-in expired: sekimore login dev-a
  zone VM running 9 days: sekimore suspend shop
```

`suspend` saves the zone VM in about 0.7 s and returns its memory at once. Nothing in it keeps
running, so an open ssh session ends. `up`, `ssh` and `open` resume it in about 1.5 s, with one
line:

```console
$ sekimore suspend shop
shop
$ sekimore ls
NAME  STATUS
shop  suspended
shop.trusted:/work$ git commit -m release
Connection to shop.trusted closed by remote host.
$ ssh shop.sandbox
resumed shop (1.5s)
shop.sandbox:/work$
```

`halt` still stops it fully. The sign-in from journey 15 has expired by now; `status` says so,
and nothing opens by itself:

```console
$ sekimore halt shop
shop
$ sekimore status
notes  stopped
shop   stopped  profile dev-a: sign-in expired: sekimore login dev-a
shop2  stopped
tool   stopped
```

- The threshold is a constant of the mock (`STALE_DAYS`), and `mock wait <days>` moves its clock.
- A running zone VM also keeps the version it started on (`ls` shows it); this is the reminder.

### 18. Sign-in: the gateway asks, you choose when

**Steps: 1** (`sekimore login`), when you choose. A profile the sandbox uses (here a model through
the gateway) needs a sign-in. When a request needs one, the gateway only asks: the request fails
where the caller sees it, the host shows one notice, and `status` keeps the line.

```console
$ ssh shop.sandbox
==> shop: starting
shop.sandbox:/work$
$ mock edit shop --profile bedrock
(mock) shop: .sekimore/config.yml: + profiles: bedrock
$ sekimore approve shop
--- shop: approved a9a25e2
+++ shop: .sekimore/config.yml
+profile bedrock (aws, sandbox, sign-in example.awsapps.com): bedrock:InvokeModel on anthropic.claude-*
approve the rules? [y/N] y
$ sekimore config profiles.bedrock.role arn:aws:iam::111122223333:role/model-user
shop.sandbox:/work$ ./ask-model.sh
ask-model.sh: no credentials
sekimore-gw: profile bedrock: not signed in
(mock) host notice: shop: profile bedrock: not signed in: sekimore login bedrock
```

```console
$ sekimore status shop
shop: running
  ssh shop.sandbox | ssh shop.trusted | sekimore code shop
  profile bedrock: not signed in: sekimore login bedrock
  profile dev-a: sign-in expired: sekimore login dev-a
```

The page opens only when you ask for it, with `sekimore login` or the "Sign in" button in Desk:

```console
$ sekimore login bedrock
https://example.awsapps.com/start/#/device?user_code=WDQB-XLRT
(mock) browser opened
shop.sandbox:/work$ ./ask-model.sh
ask-model.sh: 200 OK
```

- The URL is printed before the browser opens, so you can see where it goes.
- Only `https`, and only the host the provider named when the profile was approved. Anything
  else is refused and nothing opens.
- A request from a zone, `up`, `ssh` or `status` never opens a page, however often the gateway
  asks.

### 19. Underneath: sekimore-vm and sekimore-gw

**Steps: 0** on a normal day. The two products under Desk have their own CLIs, for using them
alone and for looking underneath. Under Desk they list and report; a change goes through `sekimore`.

```console
$ sekimore vm status
desk-gw            running
notes              stopped
shop               running
shop2              stopped
tool               stopped
wire shop/sandbox  linked
wire shop/trusted  linked
$ sekimore vm suspend shop
error: shop: run by sekimore-desk
hint: sekimore suspend shop
$ sekimore vm container ls
NAME     VM     STATE
sandbox  notes  stopped
trusted  notes  stopped
sandbox  shop   running
trusted  shop   stopped
sandbox  shop2  stopped
trusted  shop2  stopped
sandbox  tool   stopped
trusted  tool   stopped
```

- sekimore-vm knows VMs, containers, wires, folders and listeners, by the names Desk gave them.
  It has no word for a project, a rule or a secret.
- A VM Desk runs is refused with the `sekimore` command that does it, so Desk's records stay true.

```console
$ sekimore gw status shop.trusted
rules 3a3fc05
profile dev-a: sign-in expired
$ sekimore gw approve shop.sandbox
error: this gateway is run by sekimore-desk: changes go through it
hint: sekimore approve shop
$ sekimore gw log -n 3
day 9  shop.sandbox  rules 3a3fc05 approved
day 9  shop.trusted  rules 3a3fc05 approved
day 9  sign-in  profile bedrock signed in
```

- sekimore-gw knows tenants, not projects or zones. A change to a tenant Desk runs is refused
  the same way.

### Not in the mock yet: work services

TODO: work services (documents, tasks, a graph DB, RAG) reached through the gateway. Each data
set has a list of the projects that can see it: a common set for all projects, a client's set
for that client's projects only, a project's own set. Only a person's approval adds a project
to a list (never a project file or the AI agent). Writes are not limited to the trusted zone,
and the gateway records who wrote (project and zone). The journeys for adding a project to a
data set, and for what `status` and the record log show, are still to be written.

## The rules

### Where each setting lives

| Setting | Place | Shared | Written with |
|---|---|---|---|
| Built-in rules, the container's layer | Desk's bundle | with Desk | nobody: they change with Desk |
| The project's destinations, base images, secret destinations, profiles, port names, what differs for the trusted zone (`trusted:`) | `.sekimore/config.yml` | git | an editor, then `sekimore approve` (port names need none) |
| Your own extras for a project's trusted zone | gateway settings | no | `sekimore config <project>.trusted.add <domains>` |
| Your values for a profile (role, how you sign in) | gateway settings | no | `sekimore config profiles.<name>.<key> <value>` |
| Container | `.sekimore/Dockerfile` | git | an editor, then `sekimore approve` for the trusted zone |
| Zone VM size (memory, cpus, disk quota, disk file), the host side of a folder (`folders.work`), per project | Desk `[projects.<name>]` | no | `sekimore config <project>.<key> <value>` |
| Automatic updates, the names proxy | Desk `[updates]` `[names]` | no | `sekimore config` or an editor |
| The ceiling | gateway settings | no | `sekimore config ceiling.deny_domains` |
| Memory limit, VM defaults | sekimore-vm `[limits]` `[defaults]` | no | `sekimore config limits.memory 24G` (passed to sekimore-vm); `sekimore vm config` when it runs alone |
| Secret values | OS keychain | no | `sekimore secret set` |
| Approvals and their records | Desk | no | `sekimore approve` |

- Desk's settings are in `~/.config/sekimore-desk/config.toml`. The gateway settings are one document
  Desk keeps for the gateway without reading it; after the gateway's VM is rebuilt, or if
  something in it changes them, the next start puts your copy back.
- Order for a VM size: `[projects.<name>]` in Desk, then sekimore-vm's `[defaults]`.
- What the gateway runs: its built-in rules plus the approved copy of the project's rules,
  cut down by the ceiling.
- `sekimore config --show-origin <project> [key]` prints each value in effect with the place it
  came from (`sekimore-gw:<version>`, `project:`, `gateway settings`, `sekimore-desk:`, `sekimore-vm:`,
  `keychain`), and for project rules the approval it belongs to. It is the only place to look.

### Versioning the project config

- `config.yml` carries one integer: `schema: N`. No minimum version and no feature flags: a
  person compares one number, and Desk knows which schemas it reads.
- Desk reads every schema from 1 up to its own newest. Dropping an old schema, if it ever
  happens, is announced one version ahead in `status`.
- The file has two readers: the gateway reads the rules, Desk reads `ports`. A key neither reads
  means nothing of the file is applied, not even the part that is understood.
- **Newer Desk, older file:** read as it is. Never rewritten, never warned about.
- **Older Desk, newer file, or a key it does not know:** not applied, not even in part. An
  ignored key in a rules file could widen access. The project keeps its approved rules, and
  `status` shows `sekimore update`, with the version that reads the file when the update
  check says so. An old version cannot know by itself which schema a new key belongs to.
- **A file moves to a newer schema** only when it starts using a newer key. `approve` shows the
  change to the file and the rule change together and asks once (journey 11). The file is
  written in the project folder; the person commits it.
- **Approvals** are bound to the project and to the rules' content. An update does not
  touch them. Port names are outside the approval.
- **Desk's settings** have their own format number. An update rewrites them in one step and
  keeps the previous file. Going back rewrites them the other way and says what, if anything,
  the older format cannot hold.

### Update

- Each product has its own version; Desk names the sekimore-vm and the sekimore-gw it runs
  with. A person sees one version and one update: Desk's.
- **Desk updates itself.** It downloads in the background and switches when no zone VM is running,
  or as a project starts. Running work is never interrupted: a running zone VM stays on its version
  until its own next start. `status` says `sekimore-desk 0.5.0 downloaded: used from the next up`, and
  afterwards `ls` shows which projects still run the older version.
- `sekimore update` is for "now": one question, then what runs restarts (about 10 s each;
  ssh and VS Code reconnect). No question when nothing runs. Projects that were running are
  running again afterwards.
- `sekimore config updates.auto off` leaves only the manual command.
- Nothing in a project is rewritten, and there is nothing to migrate per project. When a
  project file must move to a newer schema, `approve` shows the diff of that file and asks once.
- A version whose gateway fails its health check is dropped by Desk itself: it stays on, or
  returns to, the version before, says so, and skips that version.
- `sekimore update --rollback` returns to the kept previous version, after a question. Right
  after an automatic rollback it changes nothing and says so. `--to <version>` names an older
  one.
- After a step back by the person, automatic updates wait for a version newer than the one left.
- A project whose approved rules need the newer version is stopped by the step back and starts
  again by itself when Desk is updated.

### Secrets

- Values live in the OS keychain. Not in a repo, not in a settings file, not in a VM.
- `config.yml` names a secret, the one host it may go to, the header, and the zone (`sandbox`,
  `trusted` or `both`). All four are part of what you approve, so an edited file cannot redirect
  a secret without you seeing it.
- The gateway adds the secret to matching requests on the way out. The sandbox zone never holds a
  secret. Neither does the trusted zone: "for the trusted" means the gateway uses it on the trusted
  wire only.
- A missing secret is asked for at `clone`, `approve`, `up` and `ssh` when a terminal is
  attached; with none, `status` shows it. It is never a separate chore, and it never blocks:
  skipping it starts the project all the same.
- A request that needs a missing secret fails at the gateway with `secret <name> not set`,
  which the AI agent sees, and the host shows one notice.
- There is no unlock step. The OS keychain is unlocked by the login session.
- `status` and `secret ls` show names and whether they are set. No command prints a value.
- Removing a project deletes its own values, and shared values no other project names.

### Profiles and sign-in

- A profile is a rule: `config.yml` names it, its provider, its zone and what it may do, and
  `approve` shows it. Which account and role it maps to is yours, in the gateway settings.
- The gateway issues short-lived credentials for it. For the trusted zone a host prompt asks
  first, naming the tenant, the profile and the role; a yes holds until what was issued expires
  or the project is halted.
- When a profile needs a sign-in, the gateway only asks: one host notice, a `status` line with
  `sekimore login <profile>`. It never opens a page.
- `sekimore login <profile>` (or "Sign in" in Desk) prints the page, then opens it in the browser.
  Only `https`, and only the host the provider named when the profile was approved.

### One zone VM, two zones, one folder

- Each project has one zone VM. The sandbox zone and the trusted zone are two unprivileged
  containers in it, each with its own ssh name and its own wire to its own tenant in the gateway.
- Both zones see the same `/work`. There is no sync between zones: a change in one is in the
  other at once, a delete included.
- The folder `work` is kept in step between the zone VM and, optionally, a host folder
  (`<project>.folders.work`).
- A mass delete or rewrite pauses the sync to the host for that project until `sync` (send it
  on, after a question) or `restore` (put the files back, in both zones). It is never part of
  an approval.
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
- Your gateway settings can do the same for you alone: `sekimore config <project>.trusted.add
  <domains>` and `<project>.trusted.remove`. They are yours, so there is nothing to approve.
- The ceiling cuts all of it.
- `approve` shows a change under `trusted:` like any other rule change.
- `config --show-origin <project> trusted` marks each rule `sandbox (base)`, `project trusted +`,
  `project trusted -`, `own trusted +` or `own trusted -`.

### Credentials

Credentials never live in a zone VM.

| What | Who provides it | The person sees |
|---|---|---|
| Cloud credentials | the gateway, for an approved profile (journey 15) | a host prompt naming the tenant, the profile and the role |
| Model access for the sandbox | the gateway signs the request with an approved profile (journey 18) | nothing, once signed in |
| HTTP tokens | secrets, added by the gateway on the way out (above) | nothing |
| ssh keys | Desk forwards the host's ssh-agent into the trusted zone, through the VM's request channel | optionally a confirmation on each use (`ssh-add -c`), or keys limited to named hosts (`ssh-add -h`) |

- Desk knows no cloud. It carries the trusted zone's request to the gateway and shows the
  prompt; what a profile may issue is the gateway's.
- sekimore-vm only offers the channel. It does not read what goes through it.
- The sandbox gets no ssh-agent forwarding.

### exec

- `sekimore exec <project> -- <command>` runs in the sandbox's container from the host;
  `sekimore exec <project> -- <command>` does the same from the trusted zone. `-i` and `-t` mean
  what they mean for `docker exec`.
- From the trusted zone the path is trusted zone → Desk → sandbox zone. There is no path the other
  way: the sandbox zone has no such client and cannot reach the trusted zone.
- Only stdin and the arguments go along. No file, no environment variable and no credential of
  the trusted zone does.
- Output is cleaned of terminal control sequences that could spoof the prompt, set the title
  or write the clipboard (OSC 52). With `-t`, colours and cursor movement pass so that a shell
  works; title and clipboard writes are still removed. `--raw` passes everything, and only
  when asked.
- In the trusted zone the client, `sekimore`, offers `exec` and nothing else.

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
  | Tenant in the gateway | `shop.sandbox` | `shop.trusted` |

- Desk gives the names; sekimore-vm and sekimore-gw only carry them as labels.
- The trusted zone's names are beside the sandbox zone's, not under them, so a cookie a page from the
  sandbox zone sets for `shop.localhost` is not sent to `shop.trusted.localhost`. Whether browsers
  also refuse a cookie for `localhost` itself is for Issue #5 to check. `sandbox` and `trusted` are reserved as project,
  service and port names.
- The **names proxy** is Desk's one listener on the host (Desk's `[names]`, port 8800). It
  answers `*.localhost` and sends each name to the right zone VM, so a browser opens a service by
  name: `sekimore open <project> [name]`.
- `sekimore rename <project> <new-name>` keeps the disk, approvals, settings and secrets.
- A synced host folder that was moved: sync pauses, the zone VM is not affected, and `status`
  shows `sekimore config <project>.folders.work <path>`.
- Secret names are per computer, across projects.

### ssh

`setup` adds one line at the top of `~/.ssh/config`, and the file it includes never changes
when projects come and go:

```
Host *.sandbox *.trusted
  ProxyCommand sekimore ssh-proxy %n
  IdentityFile ~/.config/sekimore-desk/ssh/id_ed25519
  IdentitiesOnly yes
  UserKnownHostsFile ~/.config/sekimore-desk/ssh/known_hosts
  StrictHostKeyChecking yes
  ForwardAgent no
```

- Names are stable across restarts and updates, and unique across projects.
- The proxy command starts a stopped project, then connects, over sekimore-vm's flow into the
  container.
- Desk makes one client key per computer and one host key per zone, held on the host and
  given to the container at start. A rebuilt zone VM has the same host key, so there is no warning.
- Host keys are in Desk's own `known_hosts`. Checking stays strict; the person's
  `known_hosts` is not touched. `destroy` deletes the project's entry.
- `sekimore code <project> [--zone trusted]` runs `code --remote ssh-remote+<host> /work`.

### Seeing every project

- `sekimore status` answers "what needs me?": one line per project with its state, and only
  where something needs you, the command for it. A waiting update comes first.
- `sekimore status <project>` answers "where am I and what next?" (see States).
- `sekimore ls` lists running and suspended projects, like `docker ps`; `-a` adds the
  stopped ones. With `-v`: where it came from, the environment, memory, CPUs and disk.
- Disk: the zone VM's disk is a sparse file (`disk_file`, 100G; freed space returns to the
  host). What a project may use is its quota, `disk` (40G), raised with `config <project>.disk`
  at once, with no restart. Each zone's root may fill at most half of it, so one zone cannot fill
  it for the other. Growing the file itself is rare: `config <project>.disk_file` takes effect
  at the next start (`reload`) and is refused while suspended.
- `ls -v` shows used/quota per project (`4G/40G`); `inspect` splits it into the sandbox root,
  the trusted root, `/work` and the nested containers' storage, with the file size and the
  shared cache (images, the tuned image cache); `doctor` shows the total on this computer.
- `sekimore inspect <project>` is all of it for one project, as JSON, the rules and secret names
  included (never a value).
- `sekimore vm status` and `sekimore gw status` show the same from underneath, in their own
  words: VMs and wires, tenants.

## The journeys against the principles

| Journey | Steps | Easy to picture | Safe by default |
|---|---|---|---|
| 1 Install | 2 | one install, one download | no admin; one announced line in `~/.ssh/config` |
| 2 New project | 1 | a project is a name with its folder and zone VM | rules and Dockerfile shown and asked before use; declined means no network; nothing written into the repo |
| 3 Get in | 1 | the name is the host | default lands where rights are fewest; the prompt says where |
| 4 Several projects | 1 each | one table | no hidden current project; nothing is stopped for you |
| 5 Change a rule | 1 | the file asks, you approve | the old rules run until you say yes; the ceiling holds |
| 6 Environment | 1 + 1 | Dockerfile, then compose | no session cut unasked; the trusted zone only runs what was reviewed |
| 7 Two zones | 0 | one zone VM, two zones, one `/work` | secrets stay in the gateway; nothing auto-runs; mass deletes pause the host sync and ask on their own |
| 8 Secrets | 1 | a name in the file, a value in the keychain | values never printed, never in a VM |
| 9 Newer config | 0 | one number | not applied in part |
| 10 Update | 0, or 1 for now | one version for everything; Desk sees to it | never cuts running work unasked; project files untouched |
| 11 Teammates | 0 | one number | the file changes only with a shown diff |
| 12 Destroy | 1 | the name | type the name; unpushed work listed; no secret left |
| 13 Going back | 0 or 1 | the previous version is kept | going back always asks, and never two versions by accident |
| 14 exec | 1 | `docker exec`, into the sandbox | the sandbox's rights only; output cleaned; one direction |
| 15 Deploy | 1 (+3 once, for a profile) | the trusted zone's rules are the sandbox's, plus and minus; the profile is in the file, your values on your computer | no credential in a VM; the profile is approved; the host asks before anything is issued |
| 16 A known secret, new host | 1 + 1 | typed once; a new destination is its own question | an existing secret cannot go somewhere new on a quick `y` |
| 17 Left running | 0, 1 to suspend | `status` says how long; `ssh` resumes | nothing is suspended or stopped for you |
| 18 Sign-in | 1 when you choose | the gateway asks, you sign in | a page opens only on your own command, https and a named host only |
| 19 Underneath | 0 | three products, one in front | the products under Desk refuse changes to what Desk runs |

Install is two steps because the download is shown rather than hidden in the installer.
Journey 6 is the only other one above one step, and by design: the sandbox's environment and yours are
approved separately, so that what the AI agent wrote does not run with your rights unseen.

## Decided for now

- Three products: Desk (`sekimore-desk`) holds projects; sekimore-vm runs VMs; sekimore-gw guards the
  way out. Only Desk calls the other two. A person installs and updates Desk only.
- One entry command, `sekimore`: `sekimore vm ...`, `sekimore gw ...`, and Desk's commands with or
  without `desk`. Each product keeps its own binary (`sekimore-desk`, `sekimore-vm`,
  `sekimore-gw`) and can be installed alone. `sdesk` is gone.
- The project's files live in `.sekimore/`.
- `<project>.sandbox` is the sandbox zone, `<project>.trusted` the trusted zone.
- Desk updates itself where no running work is cut; a manual update asks once.
- No secret value from the keychain enters any VM in the first version.
- The trusted zone's rules are written as a difference from the sandbox's (`trusted: add: / remove:`).
- A project has one zone VM with two zones, `sandbox` and `trusted`, as containers sharing
  `/work`. Sync is between the zone VM and the host only (decided 2026-12-22).
- `sekimore approve` is one command that asks the rules and the Dockerfile separately. A mass
  delete is a separate question, `sekimore sync` / `sekimore restore`.
- `clone` runs in the zone VM; the host's git never reads the repo.
- Credentials never live in a VM. Cloud credentials come from the gateway for an approved
  profile; each person's values are in the gateway settings Desk keeps.
- A sign-in page opens only when the person types `sekimore login` (or presses "Sign in" in Desk),
  only over https, only for the host the provider named, and after the URL is printed.
- Nothing Desk ships is copied into a repo; a repo without `.sekimore/` runs on the defaults.
- A zone VM left running for days is named by `status`, one line per project, with the command
  that suspends it. It is never suspended or stopped automatically.
- `suspend` frees the memory at once; `up`, `ssh` and `open` resume (measured: save about
  0.7 s, resume about 1.5 s).
- A known secret is typed once. When a changed `config.yml` sends it to a new destination,
  `approve` marks it with a `!` line and asks a separate y/N for that item.
- The client inside the trusted zone is `sekimore` (`sekimore exec`). `sekimore exec` is the
  host's command.
- `sekimore-gw` refuses changes to tenants Desk runs, with `error:` and `hint: sekimore ...`, as
  `sekimore vm` does for VMs.
- `sekimore config` takes the VM runtime's `limits.*` and `defaults.*` too and passes them to
  sekimore-vm, so a person needs only `sekimore`. `sekimore vm config` is for running it alone.
- Gateway messages name a zone by its tenant name (`shop.trusted`). The rules key `trusted:`
  in `config.yml` stays part of the gateway's format.

## Open questions for a person

| # | Question | Options | Recommendation |
|---|---|---|---|
| 1 | A project whose approved rules Desk cannot read (after a step back) | (a) it does not start; (b) it runs on its last approval Desk can read | (a): (b) silently brings old rules back |
| 2 | The same secret name in two projects | (a) one shared value, with a per-project value on request; (b) always per project | (a): rotate once, and still a way out |
| 3 | Is `.git` in the shared `/work`, seen by both zones | (a) yes, with hooks as usual (the trusted zone adds no defenses); (b) no: the trusted zone fetches from the sandbox zone as a git remote | (a): a branch the AI agent made can be pushed by the person with no extra step. To a host folder: never |
| 4 | The real `sekimore vm status` on main shows `zone only` as a wire state, a word decision 13 keeps out of sekimore-vm | (a) rename the state (for example `guest only`); (b) keep it | (a). A note only: `crates/` is not changed in this PR |

Smaller choices made in the mock, to overrule if wrong: `ssh` to a stopped project starts it;
`halt --all` exists next to Docker's `halt $(sekimore ls -q)`;
every command names its project; a project that does not fit in memory is refused, nothing is
stopped for it; secrets are in the OS keychain; VS Code extensions come from the repo's own
`.vscode/extensions.json`; the trusted zone's service names sit beside the sandbox's
(`<svc>.<project>.trusted.localhost`); the trusted zone's difference is spelled `add:` / `remove:`
rather than `+` / `-` items, because `- - name` is a nested list in YAML and `- +name` reads
like one; the gateway's VM is named `desk-gw`; `sekimore vm status` lists the wires of
running and suspended VMs only.

## The mock

- `svm_mock.py`: one file, Python standard library. The first argument is the program
  (`sekimore`, or a product's own binary `sekimore-desk`, `sekimore-vm`, `sekimore-gw`) or `mock`, `demo`, `reset`. State is one JSON file under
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
  known secret sent somewhere new, a zone VM left running, suspend and resume, a disk nearly
  full, a profile without its values, a sign-in page that is not https, a key nothing reads, a
  host folder that moved, a version no released Desk reads), and the words each product may use.
