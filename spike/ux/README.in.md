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
 ┌──────────────────────────────────────────────────────────┐
 │ sekimore-vm: one app, one version                        │  the app (updates itself)
 │   host config + keychain: sizes, limits, ceiling, secrets│  you, on this computer
 │                                                          │
 │   project "shop"                                         │
 │   ┌─ sandbox VM ─────────────┐   ┌─ trusted VM ────────┐ │
 │   │ container                │   │ container           │ │  .sekimore/Dockerfile
 │   │  └ nested containers     │   │  └ nested containers│ │  compose.yaml
 │   │ /work  ◄── kept in step, about 2 s ──►  /work      │ │  folder `work`
 │   └──────────┬───────────────┘   └─────────┬───────────┘ │
 │         sandbox wire                  trusted wire       │
 │   ┌──────────┴─────────────────────────────┴──────────┐  │
 │   │ gateway: applies the approved rules, adds secrets │  │  .sekimore/config.yml
 │   └────────────────────────┬──────────────────────────┘  │
 └────────────────────────────┼─────────────────────────────┘
                           internet
```

A **folder** is one directory kept in step in the sandbox VM, in the trusted VM and, if you ask, on
the host. A project has one folder, `work`. Everything a VM sends goes through the gateway.

### What a person has to learn

| Concept | One line |
|---|---|
| **The app** | One install, one version, and it updates itself. It brings the VM base image, the gateway with its built-in rules, the helper binaries, and what every container needs (sshd, docker, the guest agent). Nothing of it is ever copied into a repo. |
| **Project** | A name on this computer. It has two **zones**, sandbox and trusted, each a **zone VM** (the sandbox VM, the trusted VM); the folder `work` is handed between them. **Sandbox**: where the AI agent runs, fenced. **Trusted**: where your credentials are trusted to run. Trusted does not mean safe: the tools there may be the AI agent's choice. |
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
| VM size, limits, ceiling, folders | host config | this computer | sizes: one `reload`. The rest: at once |
| Secret values | keychain | this computer | at the next request |
| Destinations, base images, secret destinations | `.sekimore/config.yml` | repo | after `approve`, at once, no restart |
| Port names (`ports:`) | `.sekimore/config.yml` | repo | at once, no approval: a name cannot widen access |
| Container | `.sekimore/Dockerfile` | repo | sandbox VM: built in the background, used from the next `reload`. Trusted VM: after `approve` |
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
| `status [project ...]` | git | only what needs you, each with `(use "...")`; `nothing to do` otherwise |
| `approve <project>` | git (`diff`, then a question) | what waits for approval, as a diff, then `approve? [y/N]`. Answering `n` is the way to just look |
| `restore <project>` | git | undo a mass delete or rewrite: puts the files back and resumes sync; one result line, the detail with `-v` |
| `config <key> [value]`, `config --list` | git | read or write the host config; silent on write |
| `config --show-origin <project> [key]` | git | every value in effect with the layer it comes from |
| `up` / `halt` / `reload <project>` | Vagrant | start, stop, restart; prints the name |
| `ssh <project> [--zone sandbox\|trusted]` | Vagrant | the same as `ssh <project>.sandbox` or `.trusted`. `--trusted` is short for `--zone trusted` |
| `exec [-i] [-t] <project> -- <command>` | Docker | run a command in the sandbox's container; also available inside the trusted VM |
| `destroy <project>` | Vagrant | delete the project's VMs and disk; the answer is its name |
| `ls [-a] [-q] [--format T]` | Docker (`ps`) | the table of projects: running ones, `-a` all, `-q` names only |
| `inspect <project>` | Docker | everything about one project, as JSON |
| `logs <project>` | Docker | the container's build and start |
| `port <project>` | Docker | what listens, as URLs |
| `secret ls` / `set` / `rm` | Docker | names and whether set; never a value |
| `rename <project> <new-name>` | Docker | |
| `code <project> [--zone Z]`, `open <project> [name] [--zone Z]` | | VS Code over Remote-SSH; the browser |
| `setup`, `doctor`, `update`, `version` | | the app itself |

Rules and the environment are edited in the files, so the CLI is rarely used for editing, and
`sekimore-vm help` lists only the everyday commands: `clone`, `up` / `halt`, `ssh` / `code`,
`status`, `approve`. `help --all` lists the rest.

Output, the same everywhere:

- **Success is quiet.** Nothing where git prints nothing (`config`, `approve`, `secret set`,
  `rename`), the name where Docker prints the name (`up`, `halt`, `reload`), one result line
  from `update`.
- **`==> name: ...`** lines, Vagrant's, only for what takes long: fetching, cloning, building.
- **Tables only from list commands**: `ls`, `secret ls`, `port`. No other command prints a list
  of projects, a plan or a status as a side effect.
- **Errors**: one `error:` line and one `hint:` line with the command that fixes it.
- **Detail only when asked**: `-v`, `inspect`, `--format`, `config --show-origin`. Memory and
  CPU counts appear there, and in an error when they are its cause, and nowhere else.
- **A question only where there is a decision**: an approval, restarting running projects,
  going back a version, destroying.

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

<<1:1-1>>

- The two images are the only large download.
- The ssh line is added once and announced. The file it includes is the app's; the person's own
  entries are never edited.
- `sekimore-vm doctor` lists the checks.
- `help` shows the handful of commands that cover a normal day:

<<1:2-2>>
- Skipping `setup` is fine: the first `clone` or `init` runs it.

### 2. New project

**Steps: 1** (`clone` or `init`) from a URL, a folder or a name to "ssh in / VS Code open". The approval and the
secret prompt are inline.

A teammate's repo that already has both files:

<<2:1-1>>

- Only the project's own rules are in the file and on screen. The app's built-in rules and the
  layer it adds to the container are not the project's to carry.
- The rules are shown before anything is applied. The AI agent can edit `config.yml`, so the file
  is a request, here and at every later change.
- The Dockerfile is shown too: the trusted VM, where you have more rights, is built only from a
  Dockerfile you have seen (Issue #9).
- A secret this computer already has gets a `!` line, and a question of its own, when this
  project would send it somewhere no approved rule does (journey 16).
- A secret the repo names and this computer lacks is asked for on the spot. Enter skips it;
  `status` then keeps showing the one command that fixes it.

A repo that has neither file, and a brand-new project (`sekimore-vm init <folder>` works the
same way for a folder on the host):

<<2:2-3>>

- Nothing is written into the repo, and there is nothing to approve: the project runs on the
  app's default environment and built-in rules until it adds a file of its own.

### 3. Get in: ssh and VS Code

**Steps: 1.**

<<3:1-2>>

- `ssh <project>.sandbox` lands in the sandbox's container, not in the VM around it.
  `ssh <project>.trusted` lands in the trusted VM. Same names for VS Code Remote-SSH.
- The prompt says where you are (`shop.sandbox`, `shop.trusted`), and so does the VS Code window
  title. `sekimore-vm ssh shop [--zone trusted]` is the same thing spelled Vagrant's way.
- The VM itself is entered only to debug the app: `sekimore-vm debug shell <project>` (not in
  the mock). It has no ssh name, so nobody ends up there by habit.

A stopped project starts when you connect:

<<3:3-4>>

### 4. Several projects at once

**Steps: 1 per project.** There is no "current project": every command names its project, so a
command in the wrong terminal cannot hit the wrong one.

<<4:1-4>>

- All running VMs together stay under `limits.memory`. A project that does not fit is not
  started, and nothing else is stopped for you. This is the one place memory is mentioned
  unasked: it is the cause.
- A missing secret never stops a project. `up` offers the prompt when a terminal is attached;
  Enter skips it, the project starts anyway, and `status` keeps showing it. Only the requests
  that need the secret fail (journey 7).
- CPUs are shared, not reserved: a VM uses at most its `cpus`, and a busy one slows the others.

The same repo twice (a second branch, a second copy) is a second project with its own name,
VMs, folder and approvals:

<<4:5-6>>

The list, when asked for, and with `-a -v` everything about every project:

<<4:7-8>>

### 5. Change a rule

**Steps: 1** (`approve`). The edit itself is made by the AI, or by you in the editor.

<<5:1-3>>

Where a value comes from:

<<5:4-4>>

The ceiling is the host's last word. A project file cannot open what it denies:

<<5:5-7>>

### 6. The environment: Dockerfile and compose

**Steps: 1 for the sandbox VM** (`reload`, when you choose), **1 more for the trusted VM**
(`approve`). Nobody runs a "rebuild".

<<6:1-4>>

- The sandbox VM builds the new image in the background as soon as the Dockerfile changes, under
  the sandbox's network rules. The running container is not touched until `reload`, so no
  session is cut without being asked. A stopped project simply starts on the new image.
- A build that fails leaves the old container running, and `status` says so.
- The trusted VM keeps the Dockerfile you approved until you approve the new one.

The app under development:

<<6:5-7>>

- A compose service that publishes a port gets `http://<service>.<project>.localhost:8800/`,
  with no entry in `config.yml`. The same service in the trusted VM is
  `http://<service>.<project>.trusted.localhost:8800/`.
- A listener with no compose service and no name in `ports:` (a server started by hand) is
  `http://<port>.<project>.localhost:8800/`.
- Nested containers (started by compose or docker) sit behind the same wire as the container: their outbound
  traffic follows the project's approved rules with nothing to configure.
- A secret reaches a compose service the same way as anything else: the gateway adds it on the
  way out. The service never holds it.

### 7. Two zones per project: the AI agent prepares, you finish

**Steps: 0 to hand over.** The project folder is the handoff: what the AI agent writes is in the
trusted VM about 2 s later, and the other way round.

<<7:1-4>>

- The sandbox VM cannot reach the deploy host; the trusted VM can.
- Nothing from the project folder runs by itself in the trusted VM. When something is skipped,
  the person is told what.

A request that needs a secret this computer does not have fails at the gateway with a message
the caller sees, the AI agent included, and the host gets one notification. Setting the secret
is the whole fix; nothing restarts:

<<7:5-7>>

- The gateway adds the token on the way out. The value is in neither zone.
The same app in both zones has two URLs, and the list says which zone:

<<7:8-9>>

A mass delete does not spread on its own:

<<7:10-12>>

| Step in a handoff | Explicit? |
|---|---|
| AI agent writes files, a branch, a build | no: the folder is kept in step |
| Person edits, commits, hands back | no: the same |
| AI agent changes `config.yml` | yes: `approve` |
| AI agent changes the Dockerfile, for the trusted VM | yes: `approve` |
| Many files deleted or rewritten at once | yes: `approve`, or `restore` |
| Run a git hook, `.envrc` or a VS Code task in the trusted VM | yes: by hand, after reading |

### 8. Secrets

**Steps: 0 to set**: a missing secret is asked for where it is needed (`clone`, `approve`,
`up`, `ssh`). **1** to rotate.

<<8:1-4>>

- A project file names a secret and says where the gateway may send it. It never holds a value.
- One name is one value on this computer, shared by every project that names it: rotate once.
  A project can have its own value under the same name with `--project`.
- A teammate who lacks a secret sees it in `clone` (journey 2) and in `status` (journey 4), by
  name, with the command that sets it. A value is never printed by any command.

### 9. A project config written for a newer app

**Steps: 0.** A teammate on a newer app pushed a file this app cannot read. Meanwhile the app
has already fetched the newer version by itself:

<<9:1-5>>

The project keeps running on the rules approved before. The new file is not applied in part.

### 10. The app updates itself

**Steps: 0.** Nobody has to remember to update. The app downloads a new version in the
background and switches where no running work is cut: when nothing runs, or as a project
starts. `status` says so until then (journey 9).

<<10:1-2>>

- The project that restarted is on the new version. The ones that kept running were not
  touched; `ls` shows which, and they follow at their own next start.
- No file in any project is rewritten. Approvals stay valid.

The file from journey 9 can now be read, and is approved like any other change:

<<10:3-3>>

**Steps: 1** for "now": `sekimore-vm update` moves what still runs the older version, after one
question. With nothing running it does not ask.

<<10:4-4>>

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

<<11:1-2>>

### 12. Destroy a project, halt everything, rename

**Steps: 1 each.**

<<12:1-2>>

- Destroying deletes the work folder inside the VMs, so the command warns about what was not
  pushed and wants the project's name typed, not `y`.
- No secret is left behind: the project's own values go, and a shared value goes when no other
  project names it.

<<12:3-4>>

### 13. An update that breaks, and going back

**Steps: 0** when a new version cannot start: the app goes back by itself.

<<13:1-4>>

Asking for a rollback after that does not go one more version down. It says what already
happened:

<<13:5-5>>

**Steps: 1** to go back by choice, always after a question. A project whose approved rules need
the newer app does not run on the older one: not on a partial reading of them, and not on an
older approval.

<<13:6-7>>

Updating again needs no question, since nothing runs, and starts what the step back had stopped:

<<13:8-9>>

### 14. Run something in the sandbox

**Steps: 1**, from the host or from inside the trusted VM, the way `docker exec` works.

<<14:1-1>>

Inside the trusted VM the same command is a small client. It reaches the host, and the host
relays into the sandbox VM's container:

<<14:2-5>>

- The command runs with the sandbox's rights and under the sandbox's network rules, not yours.
- The output comes from the sandbox. Sequences that could set the window title, write the
  clipboard or redraw a fake prompt are removed, and the client says so. `--raw` keeps them.
- With `-it` the prompt is the sandbox's, `shop.sandbox`, as with `ssh shop.sandbox`.

### 15. Deploy from the trusted VM

**Steps: 1**, the answer to one prompt on the host (a plugin adds one `approve` and one `config` per person, once). The trusted VM's rules are the sandbox's
rules plus and minus a few lines, written in the same file:

```yaml
allow_domains:            # the sandbox's rules, and the base of the trusted VM's
  - github.com
  - registry.npmjs.org
trusted:                  # only what differs for the trusted VM
  add:
    - "*.cloud.example.com"
  remove:
    - registry.npmjs.org
```

`approve` showed these lines with the rest (journey 2). A person can add their own extras in
the host config, and `--show-origin` marks where each rule of the trusted VM comes from:

<<15:1-2>>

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

<<15:3-10>>

- What is issued is short-lived, handed to the process that asked, and not written in the VM.
- The prompt names the project, the VM, the plugin and the role.
- The plugin's own secret parts stay in the gateway's store, as with any secret.
- The sandbox gets nothing, whatever the file says.

### 16. The AI agent points a known secret at a new host

**Steps: 1 more question**, only when it matters. A secret is typed once. When `config.yml`
sends one this computer already has to a destination no approved rule sends it to, `approve`
marks it with a `!` line and asks about that item on its own, even if the rest of the diff
is fine and even with `--yes`. Declining leaves the old rules running and approves nothing.

<<16:1-3>>

- No retyping: the value stays in the keychain, bound to the destinations you approved.
- Only a known secret is marked. A secret this computer lacks is asked for after the approval, as before.

### 17. A VM left running for days

**Steps: 0.** `status` names a zone VM that has run for 3 days or more, one line each, with the
command that stops it. Nothing stops it for you.

<<17:1-5>>

- The threshold is a constant of the mock (`STALE_DAYS`), and `mock wait <days>` moves its clock.
- A running VM also keeps the version it started on (`ls` shows it); this is the reminder.

## The rules
## The rules

### Where each setting lives

| Setting | Place | Shared | Written with |
|---|---|---|---|
| Built-in rules, the container's app layer | the app | with the app | nobody: they change with the app |
| The project's destinations, base images, secret destinations, port names, what differs for the trusted VM (`trusted:`) | `.sekimore/config.yml` | git | an editor |
| Your own extras for a project's trusted VM | host config `[projects.<name>]` | no | `sekimore-vm config <project>.trusted.add <domains>` |
| Which gateway plugin a project uses, and its rules | `.sekimore/config.yml` `plugins:` | git | an editor, then `approve` |
| Your values for a plugin (role, keys) | host config `[plugins.<name>]` | no | `sekimore-vm config plugins.<name>.<key> <value>` |
| Container | `.sekimore/Dockerfile` | git | an editor |
| VM size, the host side of a folder (`folders.work`), per project | host config `[projects.<name>]` | no | `sekimore-vm config <project>.<key> <value>` or an editor |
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
- **The app updates itself.** It downloads in the background and switches when no VM is running,
  or as a project starts. Running work is never interrupted: a running VM stays on its version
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
- The gateway adds the secret to matching requests on the way out. The sandbox VM never holds a
  secret. Neither does the trusted VM: "for the trusted" means the gateway uses it on the trusted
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

### Two zones, one folder

- The folder `work`, present in the sandbox VM, in the trusted VM and optionally in a host folder
  (`<project>.folders.work`), kept in step automatically. A change is in the other zone in about 2 s.
- A mass delete or rewrite pauses the sync for that project until `approve` (apply) or
  `restore` (put the files back).
- The trusted VM starts when you first connect to it and counts toward the memory limit.
- In the trusted VM nothing from the folder runs by itself: git hooks, `.envrc` and VS Code tasks
  are off, and each skip is reported with the command to run by hand.
- The sandbox's container follows the Dockerfile as written. The trusted VM follows the
  Dockerfile as approved.

### The trusted VM's rules

- The top-level rules in `config.yml` are the sandbox's. `trusted:` lists only what differs:
  `add:` and `remove:`. With no `trusted:` section the trusted VM has the sandbox's rules.
- The host config can do the same for one person: `sekimore-vm config <project>.trusted.add
  <domains>` and `<project>.trusted.remove`. It is your own file, so there is nothing to approve.
- The ceiling cuts all of it.
- `approve` shows a change under `trusted:` like any other rule change.
- `config --show-origin <project> trusted` marks each rule `sandbox (base)`, `project trusted +`,
  `project trusted -`, `host trusted +` or `host trusted -`.

### Credentials

Credentials never live in a VM, and only the trusted VM can ask for one.

| What | Who provides it | The person sees |
|---|---|---|
| Cloud credentials | a credential plugin of the gateway (sekimore-gw's plugin mechanism: a command sidecar, with its secrets from the gateway's store). Example: AWS STS GetScopedCredentials | a host prompt naming the project, the VM and the plugin |
| HTTP tokens | secrets, added by the gateway on the way out (above) | nothing |
| ssh keys | sekimore-vm forwards the host's ssh-agent into the trusted VM | optionally a confirmation on each use (`ssh-add -c`), or keys limited to named hosts (`ssh-add -h`) |
| Anything else | a plain pass-through of your own credentials, answered from the host, when nothing narrower exists | the host's own login prompt, if any |

- sekimore-vm itself knows no cloud. It carries the trusted VM's request to the gateway and
  shows the prompt; which plugins exist and what they may issue is the gateway's configuration.
- The sandbox gets no credential, no ssh-agent forwarding and no pass-through.
- A yes is not asked for again until what was issued expires or the project is halted.

### exec

- `sekimore-vm exec <project> -- <command>` runs in the sandbox's container, from the host or
  from the trusted VM. `-i` and `-t` mean what they mean for `docker exec`.
- From the trusted VM the path is trusted VM → host (vsock) → sandbox VM. There is no path the other
  way: the sandbox VM has no such client and cannot reach the trusted VM.
- Only stdin and the arguments go along. No file, no environment variable and no credential of
  the trusted VM does.
- Output is cleaned of terminal control sequences that could spoof the prompt, set the title
  or write the clipboard (OSC 52). With `-t`, colours and cursor movement pass so that a shell
  works; title and clipboard writes are still removed. `--raw` passes everything, and only
  when asked.
- In the trusted VM the client offers `exec` and nothing else.

### Names and identity

- A project is its name on this computer: `a-z`, `0-9`, `-`. Not a path and not a URL.
- The same repo twice, two branches, or two repos with the same last name: the second `clone` is
  refused with the command that gives it its own name.
- Everything derived from the name is unique because the name is:

  | Thing | Sandbox VM | Trusted VM |
  |---|---|---|
  | ssh and VS Code host | `shop.sandbox` | `shop.trusted` |
  | Prompt | `shop.sandbox:/work$` | `shop.trusted:/work$` |
  | Service URL | `http://web.shop.localhost:8800/` | `http://web.shop.trusted.localhost:8800/` |

- The trusted VM's names are beside the sandbox VM's, not under them, so a cookie a page from the
  sandbox VM sets for `shop.localhost` is not sent to `shop.trusted.localhost`. Whether browsers
  also refuse a cookie for `localhost` itself is for Issue #5 to check. `sandbox` and `trusted` are reserved as project,
  service and port names.
- The **names proxy** is the app's one listener on the host (host config `[names]`, port 8800). It
  answers `*.localhost` and sends each name to the right zone VM, so a browser opens a service by
  name: `sekimore-vm open <project> [name]`.
- `sekimore-vm rename <project> <new-name>` keeps the disk, approvals, settings and secrets.
- A synced host folder that was moved: sync pauses, the VMs are not affected, and `status`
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
- The app makes one client key per computer and one host key per VM, held on the host and
  given to the VM at start. A rebuilt VM has the same host key, so there is no warning.
- Host keys are in the app's own `known_hosts`. Checking stays strict; the person's
  `known_hosts` is not touched. `destroy` deletes the project's entry.
- `sekimore-vm code <project> [--zone trusted]` runs `code --remote ssh-remote+<host> /work`.

### Seeing every project

- `sekimore-vm status` answers "what needs me?": per project the thing that is wrong and the
  command for it, a waiting update, and a zone VM that has run for days. `nothing to do` when there is nothing.
- `sekimore-vm ls -a` answers "what is there?": every project and whether it runs. With `-v`:
  where it came from, the approval in effect, the environment, memory and CPUs.
- `sekimore-vm inspect <project>` is all of it for one project, as JSON.
- No other command prints any of this.

## The journeys against the principles

| Journey | Steps | Easy to picture | Safe by default |
|---|---|---|---|
| 1 Install | 2 | one app, one download | no admin; one announced line in `~/.ssh/config` |
| 2 New project | 1 | a project is a name with its folder and VMs | rules and Dockerfile shown before use; declined means no network; nothing written into the repo |
| 3 Get in | 1 | the name is the host | default lands where rights are fewest; the prompt says where |
| 4 Several projects | 1 each | one table | no hidden current project; nothing is stopped for you |
| 5 Change a rule | 1 | the file asks, you approve | the old rules run until you say yes; the ceiling holds |
| 6 Environment | 1 + 1 | Dockerfile, then compose | no session cut unasked; the trusted VM only runs what was reviewed |
| 7 Two zones | 0 | one folder, two zones | secrets stay in the gateway; nothing auto-runs; mass deletes pause |
| 8 Secrets | 1 | a name in the file, a value in the keychain | values never printed, never in a VM |
| 9 Newer config | 0 | one number | not applied in part |
| 10 Update | 0, or 1 for now | one version for everything; the app sees to it | never cuts running work unasked; project files untouched |
| 11 Teammates | 0 | one number | the file changes only with a shown diff |
| 12 Destroy | 1 | the name | type the name; unpushed work listed; no secret left |
| 13 Going back | 0 or 1 | the previous version is kept | going back always asks, and never two versions by accident |
| 14 exec | 1 | `docker exec`, into the sandbox | the sandbox's rights only; output cleaned; one direction |
| 15 Deploy | 1 (+2 once, for a plugin) | the trusted VM's rules are the sandbox's, plus and minus; the plugin is in the file, your values on your computer | no credential in a VM; the plugin's rules are approved; the host asks before anything is issued |
| 16 A known secret, new host | 1 + 1 | typed once; a new destination is its own question | an existing secret cannot go somewhere new on a quick `y` |
| 17 Left running | 0 | `status` says how long | nothing is stopped for you |

Install is two steps because the download is shown rather than hidden in the installer.
Journey 6 is the only other one above one step, and by design: the sandbox's environment and yours are
approved separately, so that what the AI agent wrote does not run with your rights unseen.

## Decided for now

- The project's files live in `.sekimore/`.
- `<project>.sandbox` is the sandbox VM, `<project>.trusted` the trusted VM.
- The app updates itself where no running work is cut; a manual update asks once.
- No secret value from the keychain enters any VM in the first version.
- The trusted VM's rules are written as a difference from the sandbox's (`trusted: add: / remove:`).
- A project has two zones, `sandbox` and `trusted`; `work` is the folder handed between them.
- Credentials never live in a VM. Cloud credentials come from a credential plugin of the
  gateway; sekimore-vm itself only forwards ssh-agent and offers a plain pass-through.
- Nothing the app ships is copied into a repo; a repo without `.sekimore/` runs on the app's
  defaults.
- A zone VM left running for days is named by `status`, one line each, with the command that
  stops it. It is never stopped automatically.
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
| 3 | One `approve` when several things wait (rules, the Dockerfile, a paused mass delete) | (a) all shown, one question; (b) a mass delete gets its own question | (b): a delete should not ride along with a rule change. The mock shows (a) |
| 4 | Is `.git` kept in step between the sandbox VM and the trusted VM | (a) yes, with hooks off in the trusted VM; (b) no: the trusted VM fetches from the sandbox VM as a git remote | (a): a branch the AI agent made can be pushed by the person with no extra step. To a host folder: never |
| 5 | What `clone` fetches with, before any rule is approved | (a) the host fetches with the person's own git credentials and hands the repo to the VM; (b) the VM clones through the gateway with only the git host open | (a): nothing is open before the approval |

Smaller choices made in the mock, to overrule if wrong: `ssh` to a stopped project starts it;
`halt --all` exists next to Docker's `halt $(sekimore-vm ls -q)`;
every command names its project; a project that does not fit in memory is refused, nothing is
stopped for it; secrets are in the OS keychain; VS Code extensions come from the repo's own
`.vscode/extensions.json`; the trusted VM's service names sit beside the sandbox's
(`<svc>.<project>.trusted.localhost`); the trusted VM's difference is spelled `add:` / `remove:`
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
  known secret sent somewhere new, a VM left running, a plugin without its values, a host folder that moved, a version no released app reads).
