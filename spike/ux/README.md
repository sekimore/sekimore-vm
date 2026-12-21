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

In the mock, type `sekimore-vm mock ssh shop.sekimore` for `ssh shop.sekimore`, and
`sekimore-vm mock in shop <command>` (or `mock in shop.human <command>`) for a command typed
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
 ┌──────────────────────────────────────────────────────────┐
 │ sekimore-vm: one app, one version                        │  the app (updates itself)
 │   host config + keychain: sizes, limits, ceiling, secrets│  you, on this computer
 │                                                          │
 │   project "shop"                                         │
 │   ┌─ agent VM ───────────────┐   ┌─ human VM ─────────┐  │
 │   │ dev container            │   │ dev container      │  │  .sekimore/Dockerfile
 │   │  └ compose app (DinD)    │   │  └ compose app     │  │  compose.yaml
 │   │ /work  ◄── kept in step, about 2 s ──►  /work     │  │  the project folder
 │   └──────────┬───────────────┘   └─────────┬──────────┘  │
 │         agent wire                    human wire         │
 │   ┌──────────┴─────────────────────────────┴──────────┐  │
 │   │ gateway: applies the approved rules, adds secrets │  │  .sekimore/config.yml
 │   └────────────────────────┬──────────────────────────┘  │
 └────────────────────────────┼─────────────────────────────┘
                           internet
```

One project folder exists in the agent VM, in the human VM and, if you ask, in a folder on the
host. The three are kept in step automatically. Everything a VM sends goes through the gateway.

### What a person has to learn

| Concept | One line |
|---|---|
| **The app** | One install, one version, and it updates itself. It brings the VM base image, the gateway with its built-in rules, the helper binaries, and what every dev container needs (sshd, docker, the sync agent). Nothing of it is ever copied into a repo. |
| **Project** | A name on this computer. It has one project folder, an agent VM (the AI works there) and a human VM (you work there). |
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
| Environment | a layer on top of every dev container: sshd, the docker daemon, the sync agent. Also the default environment for a project without a Dockerfile | `.sekimore/Dockerfile`: the project's tools, with no line about the app's layer |
| The app under development | nothing | `compose.yaml` |

- **Rules in effect = the app's built-in rules + the project's approved `config.yml`, cut by the
  host's ceiling.** `sekimore-vm where` names the layer of every rule: app, project or ceiling.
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
| Built-in rules, the dev container's app layer | the app | the app | with the app's update |
| VM size, limits, ceiling, folders | host config | this computer | sizes: one `restart`. The rest: at once |
| Secret values | keychain | this computer | at the next request |
| Destinations, base images, secret destinations | `.sekimore/config.yml` | repo | after `approve`, at once, no restart |
| Port names (`ports:`) | `.sekimore/config.yml` | repo | at once, no approval: a name cannot widen access |
| Dev container | `.sekimore/Dockerfile` | repo | agent VM: built in the background, used from the next `restart`. Human VM: after `approve` |
| The app under development | `compose.yaml` | repo | `docker compose up` inside the dev container. The app does nothing |

Nothing is written twice:

- A compose service's published port becomes a URL by its service name. `ports:` in
  `config.yml` is only for listeners that have no compose service, or to rename one.
- No image name, tag or version of the app's own parts appears in any project file.
- A VM's size is in the host config only. A secret's value is in the keychain only.
- There is no `devcontainer.json`. The dev container is the Dockerfile, reached over ssh.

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
First run: fetching what the app runs (once; no admin rights):
  VM base image   182 MB  done in 14 s
  gateway image   241 MB  done in 19 s
ssh: made a key for this computer and added one line at the top of ~/.ssh/config:
  Include ~/.config/sekimore-vm/ssh_config
limits.memory = 16G (half of this computer's memory): all VMs together stay under it.
Checks:
  ok  virtualization: available to this user, no admin rights needed
  ok  bundled with the app: vfkit, gvproxy (same version, 0.4.0)
  ok  images: VM base 0.4.0, gateway 0.4.0
  ok  ssh: key present, Include line at the top of ~/.ssh/config
  ok  browser: *.localhost names resolve to this computer
Ready. Add a project: sekimore-vm add <git-url | folder | new-name>
```

- The two images are the only large download, shown with size and time.
- The ssh line is added once and announced. The file it includes is the app's; the person's own
  entries are never edited.
- `sekimore-vm doctor` prints the same checks at any later time.
- Skipping `setup` is fine: the first `add` runs it.

### 2. New project

**Steps: 1** from a URL, a folder or a name to "ssh in / VS Code open". The approval and the
secret prompt are inline.

A teammate's repo that already has both files:

```console
$ sekimore-vm add git@git.example.com:team/shop.git
shop: cloned git@git.example.com:team/shop.git (branch main) onto a new VM disk
shop: .sekimore/config.yml (schema 1), rules for the gateway:
  + image   debian:13  (base image)
  + allow   github.com
  + allow   registry.npmjs.org
  + secret  npm_token -> registry.npmjs.org (Authorization header, agent wire)
shop: .sekimore/Dockerfile, environment for the human VM (checks: ok):
  + FROM debian:13
  + RUN apt-get update && apt-get install -y git nodejs npm
Approve? [y/N] y
shop: rules 2e7e2bf approved
shop: Dockerfile 99406e6 approved for the human VM
shop: secret npm_token is not on this computer. Value (not shown; Enter to skip):
shop: secret npm_token saved in the keychain
shop: built the dev container: .sekimore/Dockerfile, then the app's layer (sshd, docker, sync agent)
shop: running (4G, 2 CPU)
Get in: ssh shop.sekimore   or   sekimore-vm code shop
```

- Only the project's own rules are in the file and on screen. The app's built-in rules and the
  layer it adds to the dev container are not the project's to carry.
- The rules are shown before anything is applied. The agent can edit `config.yml`, so the file
  is a request, here and at every later change.
- The Dockerfile is shown too: the human VM, where you have more rights, is built only from a
  Dockerfile you have seen (Issue #9).
- A secret the repo names and this computer already has is marked as such, and flagged when
  this project would send it somewhere other projects do not.
- A secret the repo names and this computer lacks is asked for on the spot. Enter skips it;
  `status` then keeps showing the one command that fixes it.

A repo that has neither file, and a brand-new project (`sekimore-vm add <folder>` works the
same way for a folder on the host):

```console
$ sekimore-vm add git@git.example.com:team/tool.git
tool: cloned git@git.example.com:team/tool.git (branch main) onto a new VM disk
tool: no .sekimore/ there, and nothing is written into it. It runs on what the app brings:
  the default environment, and the built-in rules (deb.debian.org).
  For more, the project adds its own .sekimore/config.yml or .sekimore/Dockerfile.
tool: built the dev container: the app's default environment
tool: running (4G, 2 CPU)
Get in: ssh tool.sekimore   or   sekimore-vm code tool
$ sekimore-vm add notes
notes: new empty project (git init) on a new VM disk
notes: no .sekimore/ there, and nothing is written into it. It runs on what the app brings:
  the default environment, and the built-in rules (deb.debian.org).
  For more, the project adds its own .sekimore/config.yml or .sekimore/Dockerfile.
notes: built the dev container: the app's default environment
notes: running (4G, 2 CPU)
Get in: ssh notes.sekimore   or   sekimore-vm code notes
```

- Nothing is written into the repo, and there is nothing to approve: the project runs on the
  app's default environment and built-in rules until it adds a file of its own.

### 3. Get in: ssh and VS Code

**Steps: 1.**

```console
$ ssh shop.sekimore
agent@shop:/work$    (the agent's dev container: the AI's network rules)
$ sekimore-vm code shop
Opening VS Code, window "shop [agent]": code --remote ssh-remote+shop.sekimore /work
```

- `ssh <project>.sekimore` lands in the agent's dev container, not in the VM around it.
  `ssh <project>.human.sekimore` lands in the human VM. Same names for VS Code Remote-SSH.
- The prompt says where you are (`agent@shop`, `human@shop`), and so does the VS Code window
  title.
- The VM itself is entered only to debug the app: `sekimore-vm debug shell <project>` (not in
  the mock). It has no ssh name, so nobody ends up there by habit.

A stopped project starts when you connect:

```console
$ sekimore-vm stop shop
shop: stopped (its disk stays)
$ ssh shop.sekimore
shop: stopped. Starting it for this connection ...
shop: running (4G, 2 CPU)
agent@shop:/work$    (the agent's dev container: the AI's network rules)
```

### 4. Several projects at once

**Steps: 1 per project.** There is no "current project": every command names its project, so a
command in the wrong terminal cannot hit the wrong one.

```console
$ sekimore-vm add git@git.example.com:team/blog.git
blog: cloned git@git.example.com:team/blog.git (branch main) onto a new VM disk
blog: .sekimore/config.yml (schema 1), rules for the gateway:
  + image   debian:13  (base image)
  + allow   github.com
  + allow   registry.npmjs.org
  + allow   deploy.example.com  (human VM only)
  + secret  deploy_token -> deploy.example.com (Authorization header, human wire)
  + secret  npm_token -> registry.npmjs.org (Authorization header, agent wire)  (already set on this computer)
blog: .sekimore/Dockerfile, environment for the human VM (checks: ok):
  + FROM debian:13
  + RUN apt-get update && apt-get install -y git hugo
Approve? [y/N] y
blog: rules 585dbf5 approved
blog: Dockerfile 0b35aaf approved for the human VM
blog: secret deploy_token is not on this computer. Value (not shown; Enter to skip):
blog: secret deploy_token is missing: sekimore-vm secret set deploy_token
blog: does not fit. It needs 4G; 3G of 16G is free (limits.memory).
  running: gateway 1G, notes 4G, shop 4G, tool 4G
  make room:        sekimore-vm stop <project>
  or raise the cap: sekimore-vm set limits.memory 17G
blog: added, but stopped. When there is room: sekimore-vm start blog
Get in: ssh blog.sekimore   or   sekimore-vm code blog
$ sekimore-vm stop tool notes
tool: stopped (its disk stays)
notes: stopped (its disk stays)
$ sekimore-vm start blog
blog: running (4G, 2 CPU)
```

- All running VMs together stay under `limits.memory`. A project that does not fit is not
  started, and nothing else is stopped for you: the message names the two ways out.
- CPUs are shared, not reserved: a VM uses at most its `cpus`, and a busy one slows the others.

The same repo twice (a second branch, a second copy) is a second project with its own name,
VMs, folder and approvals:

```console
$ sekimore-vm add git@git.example.com:team/shop.git
shop: already a project here (git@git.example.com:team/shop.git, branch main).
  For a second copy, give it its own name:
  sekimore-vm add git@git.example.com:team/shop.git --name shop-2
$ sekimore-vm add git@git.example.com:team/shop.git --name shop-fix --branch fix
shop-fix: cloned git@git.example.com:team/shop.git (branch fix) onto a new VM disk
shop-fix: .sekimore/config.yml (schema 1), rules for the gateway:
  + image   debian:13  (base image)
  + allow   github.com
  + allow   registry.npmjs.org
  + secret  npm_token -> registry.npmjs.org (Authorization header, agent wire)  (already set on this computer)
shop-fix: .sekimore/Dockerfile, environment for the human VM (checks: ok):
  + FROM debian:13
  + RUN apt-get update && apt-get install -y git nodejs npm
Approve? [y/N] y
shop-fix: rules 2e7e2bf approved
shop-fix: Dockerfile 99406e6 approved for the human VM
shop-fix: built the dev container: .sekimore/Dockerfile, then the app's layer (sshd, docker, sync agent)
shop-fix: running (4G, 2 CPU)
Get in: ssh shop-fix.sekimore   or   sekimore-vm code shop-fix
```

One view of everything, with the next command per project:

```console
$ sekimore-vm status
sekimore-vm 0.4.0, up to date. Memory: 13G of 16G in use.
PROJECT   FROM             VM       RULES             ENV          NEXT
blog      team/blog @main  running  approved 585dbf5  current      sekimore-vm secret set deploy_token
notes     (new here)       stopped  app rules only    app default  -
shop      team/shop @main  running  approved 2e7e2bf  current      -
shop-fix  team/shop @fix   running  approved 2e7e2bf  current      -
tool      team/tool @main  stopped  app rules only    app default  -
$ sekimore-vm secret set deploy_token
Value for deploy_token (not shown, not kept in any file):
deploy_token: saved in the keychain, shared by every project that names it.
Used from the next request by: blog. No restart.
```

### 5. Change a rule

**Steps: 1** (`approve`). The edit itself is made by the AI, or by you in the editor.

```console
$ sekimore-vm mock edit shop --allow api.example.com
(mock) shop, in the repo: .sekimore/config.yml: + allow_domains: api.example.com
$ sekimore-vm status
sekimore-vm 0.4.0, up to date. Memory: 13G of 16G in use.
PROJECT   FROM             VM       RULES                  ENV          NEXT
blog      team/blog @main  running  approved 585dbf5       current      -
notes     (new here)       stopped  app rules only         app default  -
shop      team/shop @main  running  2e7e2bf, file changed  current      sekimore-vm approve shop
shop-fix  team/shop @fix   running  approved 2e7e2bf       current      -
tool      team/tool @main  stopped  app rules only         app default  -
$ sekimore-vm approve shop
shop: .sekimore/config.yml (schema 1), rules for the gateway:
  + allow   api.example.com
Approve? [y/N] y
shop: rules 08b0e49 approved, in effect now (no restart)
```

Where a value comes from:

```console
$ sekimore-vm where shop
KEY                   VALUE                            FROM
allow                 deb.debian.org                   app 0.4.0, built in
image                 debian:13                        project: .sekimore/config.yml, approved 08b0e49
allow                 github.com                       project: .sekimore/config.yml, approved 08b0e49
allow                 registry.npmjs.org               project: .sekimore/config.yml, approved 08b0e49
allow                 api.example.com                  project: .sekimore/config.yml, approved 08b0e49
secrets.npm_token.to  registry.npmjs.org (agent wire)  project: .sekimore/config.yml, approved 08b0e49
secrets.npm_token     (set)                            keychain, shared value
ports.admin           9000                             project: .sekimore/config.yml (port names need no approval)
environment           Dockerfile 99406e6               project: .sekimore/Dockerfile
environment           sshd, docker, sync agent         app 0.4.0, added on top at build
memory                4G                               host config [defaults]
cpus                  2                                host config [defaults]
folder                (not synced to the host)         built in
limits.memory         16G                              host config [limits]
Host config: ~/.config/sekimore-vm/config.toml
```

The ceiling is the host's last word. A project file cannot open what it denies:

```console
$ sekimore-vm set ceiling.deny_domains gist.github.com
ceiling.deny_domains = gist.github.com (~/.config/sekimore-vm/config.toml). No project file can open these.
$ sekimore-vm mock edit blog --allow gist.github.com
(mock) blog, in the repo: .sekimore/config.yml: + allow_domains: gist.github.com
$ sekimore-vm approve blog
blog: .sekimore/config.yml (schema 1), rules for the gateway:
  ! allow   gist.github.com  (over your ceiling: stays blocked)
Approve? [y/N] y
blog: rules 75fb2cc approved, in effect now (no restart)
```

### 6. The environment: Dockerfile and compose

**Steps: 1 for the agent VM** (`restart`, when you choose), **1 more for the human VM**
(`approve`). Nobody runs a "rebuild".

```console
$ sekimore-vm mock edit shop --dockerfile RUN apt-get install -y ripgrep
(mock) shop, in the repo: .sekimore/Dockerfile: + RUN apt-get install -y ripgrep
$ sekimore-vm status
sekimore-vm 0.4.0, up to date. Memory: 13G of 16G in use.
PROJECT   FROM             VM       RULES             ENV                                NEXT
blog      team/blog @main  running  approved 75fb2cc  current                            -
notes     (new here)       stopped  app rules only    app default                        -
shop      team/shop @main  running  approved 08b0e49  new image ready; human VM: review  sekimore-vm approve shop
                                                                                         sekimore-vm restart shop
shop-fix  team/shop @fix   running  approved 2e7e2bf  current                            -
tool      team/tool @main  stopped  app rules only    app default                        -
$ sekimore-vm restart shop
shop: running (4G, 2 CPU), dev container from the new Dockerfile
$ sekimore-vm approve shop
shop: .sekimore/Dockerfile, environment for the human VM (checks: ok):
  + RUN apt-get install -y ripgrep
Approve? [y/N] y
shop: Dockerfile 803fe97 approved for the human VM (used at its next start)
```

- The agent VM builds the new image in the background as soon as the Dockerfile changes, under
  the agent's network rules. The running container is not touched until `restart`, so no
  session is cut without being asked. A stopped project simply starts on the new image.
- A build that fails leaves the old container running, and `status` says so.
- The human VM keeps the Dockerfile you approved until you approve the new one.

The app under development:

```console
agent@shop:/work$ docker compose up -d
 Container work-db-1  Started
 Container work-web-1  Started
$ sekimore-vm port ls shop
NAME   PORT  VM     FROM                        URL
web    3000  agent  compose service web         http://web.shop.localhost:8800/
admin  9000  -      .sekimore/config.yml ports  (nothing listens)
$ sekimore-vm open shop web
Opening http://web.shop.localhost:8800/ in your browser.
```

- A compose service that publishes a port gets `http://<service>.<project>.localhost:8800/`,
  with no entry in `config.yml`. The same service in the human VM is
  `http://<service>.<project>.human.localhost:8800/`.
- A listener with no compose service and no name in `ports:` (a dev server started by hand) is
  `http://<port>.<project>.localhost:8800/`.
- Containers started by compose sit behind the same wire as the dev container: their outbound
  traffic follows the project's approved rules with nothing to configure.
- A secret reaches a compose service the same way as anything else: the gateway adds it on the
  way out. The service never holds it.

### 7. Two VMs per project: the agent prepares, you finish

**Steps: 0 to hand over.** The project folder is the handoff: what the agent writes is in the
human VM about 2 s later, and the other way round.

```console
$ sekimore-vm mock agent-work blog
(mock) blog: the agent built the site into public/ on branch release. About 2 s later the human VM has it too.
agent@blog:/work$ curl -sI https://deploy.example.com/
curl: (56) CONNECT tunnel failed, response 403
sekimore-gw: deploy.example.com is allowed from blog's human VM only
$ ssh blog.human.sekimore
blog: human VM started (1G), from the Dockerfile you approved (0b35aaf)
Human VM: your network rules. Nothing from the project folder runs by itself here
(git hooks, .envrc and VS Code tasks are off): you run what you have read.
human@blog:/work$
human@blog:/work$ git commit -m release
[release 4b1e7c2] release
sekimore: .git/hooks/pre-commit was not run: hooks are off in the human VM.
          Read it, then run it yourself if you want it: sh .git/hooks/pre-commit
human@blog:/work$ curl -sI https://deploy.example.com/
HTTP/2 200
(mock) on the way out the gateway added the secret deploy_token; neither VM ever holds it
```

- The agent VM cannot reach the deploy host; the human VM can, and the gateway adds the token
  there. The value is in neither VM.
- Nothing from the project folder runs by itself in the human VM. When something is skipped,
  the person is told what and how to run it after reading it.

The same app in both VMs has two URLs, and the list says which VM:

```console
human@blog:/work$ docker compose up -d
 Container work-web-1  Started
$ sekimore-vm port ls blog
NAME  PORT  VM     FROM                 URL
web   3000  human  compose service web  http://web.blog.human.localhost:8800/
```

A mass delete does not spread on its own:

```console
$ sekimore-vm mock mass-delete blog
(mock) blog: the agent ran `rm -rf src/` (412 files)
$ sekimore-vm approve blog
blog: sync is paused: the agent's side deleted 412 files under src/.
  Approving deletes them in the human VM and on the host too (they go to the sync history).
  To bring them back instead: sekimore-vm approve blog --restore
Approve? [y/N] n
blog: not approved. Sync stays paused; nothing is deleted anywhere else.
$ sekimore-vm approve blog --restore
blog: 412 files under src/ are back in the agent VM; sync runs again
```

| Step in a handoff | Explicit? |
|---|---|
| Agent writes files, a branch, a build | no: the folder is kept in step |
| Person edits, commits, hands back | no: the same |
| Agent changes `config.yml` | yes: `approve` |
| Agent changes the Dockerfile, for the human VM | yes: `approve` |
| Many files deleted or rewritten at once | yes: `approve`, or `approve --restore` |
| Run a git hook, `.envrc` or a VS Code task in the human VM | yes: by hand, after reading |

### 8. Secrets

**Steps: 1** to set or rotate.

```console
$ sekimore-vm secret ls
SECRET        SET  USED BY
deploy_token  yes  blog
npm_token     yes  blog, shop, shop-fix
$ sekimore-vm secret set npm_token
Value for npm_token (not shown, not kept in any file):
npm_token: replaced in the keychain, shared by every project that names it.
Used from the next request by: blog, shop, shop-fix. No restart.
$ sekimore-vm secret set npm_token --project blog
Value for npm_token (not shown, not kept in any file):
npm_token: saved in the keychain, for blog only.
Used from the next request by: blog. No restart.
$ sekimore-vm where blog secrets
KEY                      VALUE                            FROM
secrets.deploy_token.to  deploy.example.com (human wire)  project: .sekimore/config.yml, approved 75fb2cc
secrets.npm_token.to     registry.npmjs.org (agent wire)  project: .sekimore/config.yml, approved 75fb2cc
secrets.deploy_token     (set)                            keychain, shared value
secrets.npm_token        (set)                            keychain, this project's own value
```

- A project file names a secret and says where the gateway may send it. It never holds a value.
- One name is one value on this computer, shared by every project that names it: rotate once.
  A project can have its own value under the same name with `--project`.
- A teammate who lacks a secret sees it in `add` (journey 2) and in `status` (journey 4), by
  name, with the command that sets it. A value is never printed by any command.

### 9. A project config written for a newer app

**Steps: 0.** A teammate on a newer app pushed a file this app cannot read. Meanwhile the app
has already fetched the newer version by itself:

```console
$ sekimore-vm mock edit shop-fix --allow-url https://api.example.com/v1/
(mock) shop-fix, in the repo: .sekimore/config.yml: + allow_urls: https://api.example.com/v1/
$ sekimore-vm mock edit shop-fix --schema 2
(mock) shop-fix, in the repo: .sekimore/config.yml: schema: 2
$ sekimore-vm mock release 0.5.0
(mock) sekimore-vm 0.5.0 is published (reads project config schemas 1-2)
$ sekimore-vm status
sekimore-vm 0.4.0, 0.5.0 downloaded: used from the next start. Memory: 14G of 16G in use.
PROJECT   FROM             VM              RULES                            ENV          NEXT
blog      team/blog @main  running +human  approved 75fb2cc                 current      -
notes     (new here)       stopped         app rules only                   app default  -
shop      team/shop @main  running         approved 08b0e49                 current      -
shop-fix  team/shop @fix   running         2e7e2bf, file needs a newer app  current      sekimore-vm update
tool      team/tool @main  stopped         app rules only                   app default  -
$ sekimore-vm approve shop-fix
shop-fix: .sekimore/config.yml is schema 2; this app (0.4.0) reads schema 1.
  sekimore-vm update  (0.5.0 can read it)
  Nothing changed: shop-fix keeps its approved rules.
```

The project keeps running on the rules approved before. The new file is not applied in part.

### 10. The app updates itself

**Steps: 0.** Nobody has to remember to update. The app downloads a new version in the
background and switches where no running work is cut: when nothing runs, or as a project
starts. `status` says so until then (journey 9).

```console
$ sekimore-vm restart shop-fix
sekimore-vm updated itself: 0.4.0 -> 0.5.0. To go back: sekimore-vm update --rollback
shop-fix: running (4G, 2 CPU)
$ sekimore-vm status
sekimore-vm 0.5.0, up to date. Memory: 14G of 16G in use.
PROJECT   FROM             VM                         RULES                  ENV          NEXT
blog      team/blog @main  running +human (on 0.4.0)  approved 75fb2cc       current      -
notes     (new here)       stopped                    app rules only         app default  -
shop      team/shop @main  running (on 0.4.0)         approved 08b0e49       current      -
shop-fix  team/shop @fix   running                    2e7e2bf, file changed  current      sekimore-vm approve shop-fix
tool      team/tool @main  stopped                    app rules only         app default  -
```

- The project that restarted is on the new version. The ones that kept running were not
  touched; `status` shows which, and they follow at their own next start.
- No file in any project is rewritten. Approvals stay valid.

The file from journey 9 can now be read, and is approved like any other change:

```console
$ sekimore-vm approve shop-fix
shop-fix: .sekimore/config.yml (schema 2), rules for the gateway:
  schema 1 -> 2  (teammates need sekimore-vm 0.5.0 or newer)
  + allow   https://api.example.com/v1/  (this URL prefix only)
Approve? [y/N] y
shop-fix: rules 730c11a approved, in effect now (no restart)
```

**Steps: 1** for "now": `sekimore-vm update` moves what still runs the older version, after one
question. With nothing running it does not ask.

```console
$ sekimore-vm update
sekimore-vm 0.5.0: some projects still run an older version
  gateway   running  restarts
  blog      running  restarts (about 10 s; ssh and VS Code reconnect)
  notes     stopped  nothing now; uses 0.5.0 at its next start
  shop      running  restarts (about 10 s; ssh and VS Code reconnect)
  shop-fix  running  already on 0.5.0
  tool      stopped  nothing now; uses 0.5.0 at its next start
  not touched: disks, approvals, secrets, and every file in your projects
Restart what runs now? [y/N] y
Done: sekimore-vm 0.5.0 (reads project config schemas 1-2).
sekimore-vm 0.5.0, up to date. Memory: 14G of 16G in use.
PROJECT   FROM             VM              RULES             ENV          NEXT
blog      team/blog @main  running +human  approved 75fb2cc  current      -
notes     (new here)       stopped         app rules only    app default  -
shop      team/shop @main  running         approved 08b0e49  current      -
shop-fix  team/shop @fix   running         approved 730c11a  current      -
tool      team/tool @main  stopped         app rules only    app default  -
```

`sekimore-vm set updates.auto off` turns the automatic part off; `status` then shows the new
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
(mock) shop, in the repo: .sekimore/config.yml: + allow_urls: https://api.example.com/v2/
$ sekimore-vm approve shop
shop: .sekimore/config.yml uses `allow_urls:`, which needs schema 2. Change to the file:
  - schema: 1
  + schema: 2
  Teammates then need sekimore-vm 0.5.0 or newer. You commit the file; the app does not.
shop: .sekimore/config.yml (schema 2), rules for the gateway:
  + allow   https://api.example.com/v2/  (this URL prefix only)
Write the file and approve? [y/N] y
shop: rules e0d09f2 approved, in effect now (no restart)
```

### 12. Remove a project, stop everything, rename

**Steps: 1 each.**

```console
$ sekimore-vm remove blog
blog: this deletes its VMs and its disk, the work folder included.
  not pushed: 1 changed file
  secret npm_token (this project's own value): deleted
  secret deploy_token: deleted, nothing else uses it
  secret npm_token: kept, still used by shop, shop-fix
Type the project name to remove it: blog
blog: removed
$ sekimore-vm secret ls
SECRET     SET  USED BY
npm_token  yes  shop, shop-fix
```

- Removing deletes the work folder inside the VMs, so the command lists what was not pushed and
  wants the project's name typed, not `y`.
- No secret is left behind: the project's own values go, and a shared value goes when no other
  project names it.

```console
$ sekimore-vm stop --all
notes: already stopped.
shop: stopped (its disk stays)
shop-fix: stopped (its disk stays)
tool: already stopped.
gateway: stopped (no project is running)
$ sekimore-vm rename shop-fix shop2
shop-fix is now shop2: ssh shop2.sekimore, http://<name>.shop2.localhost:8800/
Its disk, approvals, settings and secrets came along.
```

`sekimore-vm remove --all` asks for the words `remove-all`.

### 13. An update that breaks, and going back

**Steps: 0** when a new version cannot start: the app goes back by itself.

```console
$ sekimore-vm start shop
shop: running (4G, 2 CPU)
$ sekimore-vm mock release 0.5.1
(mock) sekimore-vm 0.5.1 is published (reads project config schemas 1-2)
$ sekimore-vm mock break 0.5.1
(mock) the gateway of 0.5.1 will fail to start
$ sekimore-vm update
sekimore-vm 0.5.0 -> 0.5.1
  together, as one version: the app, VM base image, gateway image, vfkit, gvproxy, the sync agent in the VMs
  gateway  running  restarts
  notes    stopped  nothing now; uses 0.5.1 at its next start
  shop     running  restarts (about 10 s; ssh and VS Code reconnect)
  shop2    stopped  nothing now; uses 0.5.1 at its next start
  tool     stopped  nothing now; uses 0.5.1 at its next start
  not touched: disks, approvals, secrets, and every file in your projects
Restart what runs now? [y/N] y
gateway: did not start on 0.5.1 (no answer to the health check in 30 s)
Went back to 0.5.0 by itself: you are on 0.5.0, and nothing else changed. Running again: gateway, shop.
0.5.1 is skipped; a later version is tried as usual.
```

Asking for a rollback after that does not go one more version down. It says what already
happened:

```console
$ sekimore-vm update --rollback
Already done: 0.5.1 failed its health check and sekimore-vm went back to 0.5.0 by itself.
You are on 0.5.0. Nothing changed now.
For an older version, name it: sekimore-vm update --to 0.4.0
```

**Steps: 1** to go back by choice, always after a question. A project whose approved rules need
the newer app does not run on the older one: not on a partial reading of them, and not on an
older approval.

```console
$ sekimore-vm update --to 0.4.0
sekimore-vm 0.5.0 -> 0.4.0 (older)
  together, as one version: the app, VM base image, gateway image, vfkit, gvproxy, the sync agent in the VMs
  the app's built-in rules: - security.debian.org
  gateway  running  restarts
  notes    stopped  nothing now; uses 0.4.0 at its next start
  shop     running  stops: its approved rules are schema 2, 0.4.0 reads schema 1. It starts again when the app is updated
  shop2    stopped  will not start: its approved rules are schema 2, 0.4.0 reads schema 1
  tool     stopped  nothing now; uses 0.4.0 at its next start
  host config: format 2 -> 1, rewritten in one step; nothing is lost
  not touched: disks, approvals, secrets, and every file in your projects
Go back to 0.4.0? [y/N] y
Done: sekimore-vm 0.4.0 (reads project config schema 1). Automatic updates wait for a version newer than 0.5.0.
sekimore-vm 0.4.0, 0.5.0 is out (you went back to this version): sekimore-vm update. Memory: 0G of 16G in use.
PROJECT  FROM             VM       RULES                       ENV          NEXT
notes    (new here)       stopped  app rules only              app default  -
shop     team/shop @main  stopped  blocked: needs a newer app  current      sekimore-vm update
shop2    team/shop @fix   stopped  blocked: needs a newer app  current      sekimore-vm update
tool     team/tool @main  stopped  app rules only              app default  -
$ sekimore-vm start shop
shop: not started. Its approved rules are schema 2; this app (0.4.0) reads schema 1.
  sekimore-vm update  (0.5.0 can read it)
  or put the file back to a schema this app reads, then: sekimore-vm approve shop
```

Updating again needs no question, since nothing runs, and starts what the step back had stopped:

```console
$ sekimore-vm update
sekimore-vm 0.4.0 -> 0.5.0
  together, as one version: the app, VM base image, gateway image, vfkit, gvproxy, the sync agent in the VMs
  the app's built-in rules: + security.debian.org
  notes  stopped  nothing now; uses 0.5.0 at its next start
  shop   stopped  starts again: it was running when the app went back
  shop2  stopped  nothing now; uses 0.5.0 at its next start; its config.yml (schema 2) can be read again
  tool   stopped  nothing now; uses 0.5.0 at its next start
  host config: format 1 -> 2, rewritten in one step; the old one is kept as config.toml.0.4.0
  not touched: disks, approvals, secrets, and every file in your projects
Done: sekimore-vm 0.5.0 (reads project config schemas 1-2). To go back: sekimore-vm update --rollback
sekimore-vm 0.5.0, up to date; 0.5.1 failed its health check here and is skipped. Memory: 5G of 16G in use.
PROJECT  FROM             VM       RULES             ENV          NEXT
notes    (new here)       stopped  app rules only    app default  -
shop     team/shop @main  running  approved e0d09f2  current      -
shop2    team/shop @fix   stopped  approved 730c11a  current      -
tool     team/tool @main  stopped  app rules only    app default  -
```

## The rules

### Where each setting lives

| Setting | Place | Shared | Written with |
|---|---|---|---|
| Built-in rules, the dev container's app layer | the app | with the app | nobody: they change with the app |
| The project's destinations, base images, secret destinations, port names | `.sekimore/config.yml` | git | an editor |
| Dev container | `.sekimore/Dockerfile` | git | an editor |
| VM size, synced host folder, per project | host config `[projects.<name>]` | no | `sekimore-vm set <project>.<key>` or an editor |
| Defaults, memory limit, ceiling, automatic updates | host config `[defaults]` `[limits]` `[ceiling]` `[updates]` | no | `sekimore-vm set` or an editor |
| Secret values | OS keychain | no | `sekimore-vm secret set` |
| Approvals | the app's state | no | `sekimore-vm approve` |

- Order for a host setting: `[projects.<name>]`, then `[defaults]`, then built in.
- What the gateway runs: the app's built-in rules plus the approved copy of the project's rules,
  cut down by `[ceiling]`.
- `sekimore-vm where <project> [key]` prints each value in effect with the layer it came from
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
  and its built-in rules, vfkit, gvproxy, and the app's layer in the dev containers (sshd,
  docker, the sync agent).
- **The app updates itself.** It downloads in the background and switches when no VM is running,
  or as a project starts. Running work is never interrupted: a running VM stays on its version
  until its own next start. `status` shows `0.5.0 downloaded: used from the next start`, and
  afterwards which projects still run the older version.
- `sekimore-vm update` is for "now": one question, then what runs restarts (about 10 s each;
  ssh and VS Code reconnect). No question when nothing runs. Projects that were running are
  running again afterwards.
- `sekimore-vm set updates.auto off` leaves only the manual command.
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
- `config.yml` names a secret, the one host it may go to, the header, and the wire (`agent`,
  `human` or `both`). All four are part of what you approve, so an edited file cannot redirect
  a secret without you seeing it.
- The gateway adds the secret to matching requests on the way out. The agent VM never holds a
  secret. Neither does the human VM: "for the human" means the gateway uses it on the human
  wire only.
- A request that needs a missing secret is refused by the gateway with a message that names the
  secret and the command.
- `status` and `secret ls` show names and whether they are set. No command prints a value.
- Removing a project deletes its own values, and shared values no other project names.

### Two VMs, one folder

- One project folder, present in the agent VM, in the human VM and optionally in a host folder
  (`<project>.folder`), kept in step automatically. A change is on the other side in about 2 s.
- A mass delete or rewrite pauses the sync for that project until `approve` (apply) or
  `approve --restore`.
- The human VM starts when you first connect to it and counts toward the memory limit.
- In the human VM nothing from the folder runs by itself: git hooks, `.envrc` and VS Code tasks
  are off, and each skip is reported with the command to run by hand.
- The agent's dev container follows the Dockerfile as written. The human VM follows the
  Dockerfile as approved.

### Names and identity

- A project is its name on this computer: `a-z`, `0-9`, `-`. Not a path and not a URL.
- The same repo twice, two branches, or two repos with the same last name: the second `add` is
  refused with the command that gives it its own name.
- Everything derived from the name is unique because the name is:

  | Thing | Agent VM | Human VM |
  |---|---|---|
  | ssh and VS Code host | `shop.sekimore` | `shop.human.sekimore` |
  | Prompt | `agent@shop:/work$` | `human@shop:/work$` |
  | Service URL | `http://web.shop.localhost:8800/` | `http://web.shop.human.localhost:8800/` |

- The human VM's names are beside the agent VM's, not under them, so a cookie a page from the
  agent VM sets for `shop.localhost` is not sent to `shop.human.localhost`. Whether browsers
  also refuse a cookie for `localhost` itself is for Issue #5 to check. `human` is reserved as a project,
  service and port name.
- `sekimore-vm rename <project> <new-name>` keeps the disk, approvals, settings and secrets.
- A synced host folder that was moved: sync pauses, the VMs are not affected, and `status`
  shows `sekimore-vm set <project>.folder <path>`.
- Secret names are per computer, across projects.

### ssh

`setup` adds one line at the top of `~/.ssh/config`, and the file it includes never changes
when projects come and go:

```
Host *.sekimore
  ProxyCommand sekimore-vm ssh-proxy %n
  IdentityFile ~/.config/sekimore-vm/ssh/id_ed25519
  IdentitiesOnly yes
  UserKnownHostsFile ~/.config/sekimore-vm/ssh/known_hosts
  StrictHostKeyChecking yes
  ForwardAgent no
```

- Names are stable across restarts and updates, and unique across projects.
- The proxy command starts a stopped project, then connects.
- The app makes one client key per computer and one host key per VM, held on the host and
  given to the VM at start. A rebuilt VM has the same host key, so there is no warning.
- Host keys are in the app's own `known_hosts`. Checking stays strict; the person's
  `known_hosts` is not touched. `remove` deletes the project's entry.
- `sekimore-vm code <project> [--human]` runs `code --remote ssh-remote+<host> /work`.

### One status command

`sekimore-vm status` is the one view: the app's version and whether an update exists, memory in
use, and per project where it came from, its VMs, the rules in effect (the approval, or why not), the environment,
and under NEXT the exact command for whatever needs action. `-` means nothing to do.

## The journeys against the principles

| Journey | Steps | Easy to picture | Safe by default |
|---|---|---|---|
| 1 Install | 2 | one app, one download | no admin; one announced line in `~/.ssh/config` |
| 2 New project | 1 | a project is a name with its folder and VMs | rules and Dockerfile shown before use; declined means no network; nothing written into the repo |
| 3 Get in | 1 | the name is the host | default lands where rights are fewest; the prompt says where |
| 4 Several projects | 1 each | one table | no hidden current project; nothing is stopped for you |
| 5 Change a rule | 1 | the file asks, you approve | the old rules run until you say yes; the ceiling holds |
| 6 Environment | 1 + 1 | Dockerfile, then compose | no session cut unasked; the human VM only runs what was reviewed |
| 7 Two VMs | 0 | one folder, two rooms | secrets stay in the gateway; nothing auto-runs; mass deletes pause |
| 8 Secrets | 1 | a name in the file, a value in the keychain | values never printed, never in a VM |
| 9 Newer config | 0 | one number | not applied in part |
| 10 Update | 0, or 1 for now | one version for everything; the app sees to it | never cuts running work unasked; project files untouched |
| 11 Teammates | 0 | one number | the file changes only with a shown diff |
| 12 Remove | 1 | the name | type the name; unpushed work listed; no secret left |
| 13 Going back | 0 or 1 | the previous version is kept | going back always asks, and never two versions by accident |

Install is two steps because the download is shown rather than hidden in the installer.
Journey 6 is the only other one above one step, and by design: the agent's environment and yours are
approved separately, so that what the agent wrote does not run with your rights unseen.

## Decided for now

- The project's files live in `.sekimore/`.
- `<project>.sekimore` is the agent VM, `<project>.human.sekimore` the human VM.
- The app updates itself where no running work is cut; a manual update asks once.
- No secret value enters any VM in the first version.
- Nothing the app ships is copied into a repo; a repo without `.sekimore/` runs on the app's
  defaults.

## Open questions for a person

| # | Question | Options | Recommendation |
|---|---|---|---|
| 1 | A VM that is never stopped stays on an old version | (a) `status` shows it, nothing more; (b) after some days `status` asks for a restart under NEXT; (c) restart it by force | (b): still never interrupts, but an old gateway does not linger unnoticed |
| 2 | A project whose approved rules the app cannot read (after a step back) | (a) it does not start; (b) it runs on its last approval the app can read | (a): (b) silently brings old rules back |
| 3 | The same secret name in two projects | (a) one shared value, with a per-project value on request; (b) always per project | (a): rotate once, and still a way out |
| 4 | A secret already on this computer, named by a new project with a new destination | (a) flagged at approval, as in the mock; (b) a value is bound to the destinations approved so far, and a new one needs the value typed again | (b): a quick `y` cannot send an existing secret somewhere new |
| 5 | One `approve` when several things wait (rules, the Dockerfile, a paused mass delete) | (a) all shown, one question; (b) a mass delete gets its own question | (b): a delete should not ride along with a rule change. The mock shows (a) |
| 6 | Is `.git` kept in step between the agent VM and the human VM | (a) yes, with hooks off in the human VM; (b) no: the human VM fetches from the agent VM as a git remote | (a): a branch the agent made can be pushed by the person with no extra step. To a host folder: never |
| 7 | What `add` clones with, before any rule is approved | (a) the host fetches with the person's own git credentials and hands the repo to the VM; (b) the VM clones through the gateway with only the git host open | (a): nothing is open before the approval |

Smaller choices made in the mock, to overrule if wrong: `ssh` to a stopped project starts it;
every command names its project; a project that does not fit in memory is refused, nothing is
stopped for it; secrets are in the OS keychain; VS Code extensions come from the repo's own
`.vscode/extensions.json`; the human VM's service names sit beside the agent's
(`<svc>.<project>.human.localhost`).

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
  known secret sent somewhere new, a host folder that moved, a version no released app reads).
