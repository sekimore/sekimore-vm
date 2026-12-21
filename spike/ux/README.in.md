<!-- Generated: edit README.in.md, then run `python3 make_readme.py`. -->
# spike/ux: one app, many projects (Issue #18)

What a person types and sees when sekimore-vm is one app with one update, and each project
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
 │ sekimore-vm: one app, one version                        │  the app (one update)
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
| **The app** | One install, one version, one update. It owns the VM base image, the gateway, the helper binaries and the agents inside the VMs. No project carries a copy of any of it. |
| **Project** | A name on this computer. It has one project folder, an agent VM (the AI works there) and a human VM (you work there). |
| **The project's files** | `.sekimore/config.yml` asks for network access. `.sekimore/Dockerfile` defines the environment. They travel with the repo through git. The AI can edit them, so they are requests. |
| **Approve** | Nothing the project asks for takes effect until you have seen it and said yes. One command: `sekimore-vm approve <project>`. |
| **Host config and secrets** | Yours, on this computer, never in a repo and never in a VM: VM sizes, the memory limit, the ceiling, secret values. |

Five. Everything else follows from them or is looked up when needed: the schema number, the
ceiling, the two wires.

### Which file controls what

| Layer | File | Lives in | A change takes effect |
|---|---|---|---|
| VM size, limits, ceiling, folders | host config | this computer | sizes: one `restart`. The rest: at once |
| Secret values | keychain | this computer | at the next request |
| Network rules, secret destinations | `.sekimore/config.yml` | repo | after `approve`, at once, no restart |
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

<<1:1-1>>

- The two images are the only large download, shown with size and time.
- The ssh line is added once and announced. The file it includes is the app's; the person's own
  entries are never edited.
- `sekimore-vm doctor` prints the same checks at any later time.
- Skipping `setup` is fine: the first `add` runs it.

### 2. New project

**Steps: 1** from a URL, a folder or a name to "ssh in / VS Code open". The approval and the
secret prompt are inline.

A teammate's repo that already has both files:

<<2:1-1>>

- The rules are shown before anything is applied. The agent can edit `config.yml`, so the file
  is a request, here and at every later change.
- The Dockerfile is shown too: the human VM, where you have more rights, is built only from a
  Dockerfile you have seen (Issue #9).
- A secret the repo names and this computer already has is marked as such, and flagged when
  this project would send it somewhere other projects do not.
- A secret the repo names and this computer lacks is asked for on the spot. Enter skips it;
  `status` then keeps showing the one command that fixes it.

A repo that has neither file:

<<2:2-2>>

- The starter rules allow the repo's own git host and nothing else. The starter files are
  written into the project folder, uncommitted, so they show up in `git status` and the team
  can commit them.

A brand-new project (`sekimore-vm add <folder>` works the same way for a folder on the host):

<<2:3-3>>

### 3. Get in: ssh and VS Code

**Steps: 1.**

<<3:1-2>>

- `ssh <project>.sekimore` lands in the agent's dev container, not in the VM around it.
  `ssh <project>.human.sekimore` lands in the human VM. Same names for VS Code Remote-SSH.
- The prompt says where you are (`agent@shop`, `human@shop`), and so does the VS Code window
  title.
- The VM itself is entered only to debug the app: `sekimore-vm debug shell <project>` (not in
  the mock). It has no ssh name, so nobody ends up there by habit.

A stopped project starts when you connect:

<<3:3-4>>

### 4. Several projects at once

**Steps: 1 per project.** There is no "current project": every command names its project, so a
command in the wrong terminal cannot hit the wrong one.

<<4:1-3>>

- All running VMs together stay under `limits.memory`. A project that does not fit is not
  started, and nothing else is stopped for you: the message names the two ways out.
- CPUs are shared, not reserved: a VM uses at most its `cpus`, and a busy one slows the others.

The same repo twice (a second branch, a second copy) is a second project with its own name,
VMs, folder and approvals:

<<4:4-5>>

One view of everything, with the next command per project:

<<4:6-7>>

### 5. Change a rule

**Steps: 1** (`approve`). The edit itself is made by the AI, or by you in the editor.

<<5:1-3>>

Where a value comes from:

<<5:4-4>>

The ceiling is the host's last word. A project file cannot open what it denies:

<<5:5-7>>

### 6. The environment: Dockerfile and compose

**Steps: 1 for the agent VM** (`restart`, when you choose), **1 more for the human VM**
(`approve`). Nobody runs a "rebuild".

<<6:1-4>>

- The agent VM builds the new image in the background as soon as the Dockerfile changes, under
  the agent's network rules. The running container is not touched until `restart`, so no
  session is cut without being asked. A stopped project simply starts on the new image.
- A build that fails leaves the old container running, and `status` says so.
- The human VM keeps the Dockerfile you approved until you approve the new one.

The app under development:

<<6:5-7>>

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

<<7:1-5>>

- The agent VM cannot reach the deploy host; the human VM can, and the gateway adds the token
  there. The value is in neither VM.
- Nothing from the project folder runs by itself in the human VM. When something is skipped,
  the person is told what and how to run it after reading it.

The same app in both VMs has two URLs, and the list says which VM:

<<7:6-7>>

A mass delete does not spread on its own:

<<7:8-10>>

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

<<8:1-4>>

- A project file names a secret and says where the gateway may send it. It never holds a value.
- One name is one value on this computer, shared by every project that names it: rotate once.
  A project can have its own value under the same name with `--project`.
- A teammate who lacks a secret sees it in `add` (journey 2) and in `status` (journey 4), by
  name, with the command that sets it. A value is never printed by any command.

### 9. A project config written for a newer app

**Steps: 1** (`update`, next journey). A teammate on a newer app pushed a file this app cannot
read:

<<9:1-5>>

The project keeps running on the rules approved before. The new file is not applied in part.

### 10. Update the app

**Steps: 1.**

<<10:1-1>>

- One version covers everything the app owns. Running VMs restart once, after one question;
  stopped projects need nothing and use the new version when they next start.
- The update ends with `status`, so each project's state and next command are on screen.
- No file in any project is rewritten. Approvals stay valid.

The file from journey 9 can now be read, and is approved like any other change:

<<10:2-2>>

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

### 12. Remove a project, stop everything, rename

**Steps: 1 each.**

<<12:1-2>>

- Removing deletes the work folder inside the VMs, so the command lists what was not pushed and
  wants the project's name typed, not `y`.
- No secret is left behind: the project's own values go, and a shared value goes when no other
  project names it.

<<12:3-4>>

`sekimore-vm remove --all` asks for the words `remove-all`.

### 13. An update that breaks, and going back

**Steps: 0** when the new version cannot start: the app goes back by itself.

<<13:1-4>>

**Steps: 1** to go back by choice. The previous version is kept whole.

<<13:5-6>>

A project whose approved rules need the newer app does not run on the older one. It is not
run on a partial reading of them, and not on an older approval. Updating again brings it back:

<<13:7-7>>

## The rules

### Where each setting lives

| Setting | Place | Shared | Written with |
|---|---|---|---|
| Network rules, secret destinations, port names | `.sekimore/config.yml` | git | an editor |
| Dev container | `.sekimore/Dockerfile` | git | an editor |
| VM size, synced host folder, per project | host config `[projects.<name>]` | no | `sekimore-vm set <project>.<key>` or an editor |
| Defaults, memory limit, ceiling | host config `[defaults]` `[limits]` `[ceiling]` | no | `sekimore-vm set` or an editor |
| Secret values | OS keychain | no | `sekimore-vm secret set` |
| Approvals | the app's state | no | `sekimore-vm approve` |

- Order for a host setting: `[projects.<name>]`, then `[defaults]`, then built in.
- What the gateway runs: the approved copy of the project's rules, cut down by `[ceiling]`.
- `sekimore-vm where <project> [key]` prints each value in effect with the file and section it
  came from, and for rules the approval it belongs to. It is the only place to look.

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

- One command, one version: the app, the VM base image, the gateway image, vfkit, gvproxy and
  the sync agent in the VMs.
- Running VMs: one question, then they restart on the new version (about 10 s each; ssh and
  VS Code reconnect). Answering no changes nothing.
- Stopped projects: nothing happens. They use the new version at their next start.
- Per project, the plan before the question and `status` after it say what happens and what is
  left to do.
- Nothing in a project is rewritten, and there is nothing to migrate per project.
- If the gateway does not come up on the new version, the app returns to the previous one by
  itself and says so.
- `sekimore-vm update --rollback` returns to the kept previous version. A project whose
  approved rules need the newer app stays stopped until the app is updated again or its file is
  approved again at a schema the older app reads.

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
| 2 New project | 1 | a project is a name with its folder and VMs | rules and Dockerfile shown before use; declined means no network |
| 3 Get in | 1 | the name is the host | default lands where rights are fewest; the prompt says where |
| 4 Several projects | 1 each | one table | no hidden current project; nothing is stopped for you |
| 5 Change a rule | 1 | the file asks, you approve | the old rules run until you say yes; the ceiling holds |
| 6 Environment | 1 + 1 | Dockerfile, then compose | no session cut unasked; the human VM only runs what was reviewed |
| 7 Two VMs | 0 | one folder, two rooms | secrets stay in the gateway; nothing auto-runs; mass deletes pause |
| 8 Secrets | 1 | a name in the file, a value in the keychain | values never printed, never in a VM |
| 9 Newer config | 1 | one number | not applied in part |
| 10 Update | 1 | one version for everything | asks before restarting; project files untouched |
| 11 Teammates | 0 | one number | the file changes only with a shown diff |
| 12 Remove | 1 | the name | type the name; unpushed work listed; no secret left |
| 13 Going back | 0 or 1 | the previous version is kept | a project never runs on rules the app cannot read |

Install is two steps because the download is shown rather than hidden in the installer.
Journey 6 is the only other one above one step, and by design: the agent's environment and yours are
approved separately, so that what the agent wrote does not run with your rights unseen.

## Open questions for a person

| # | Question | Options | Recommendation |
|---|---|---|---|
| 1 | Where the project's two files live | (a) `.sekimore/config.yml` and `.sekimore/Dockerfile`; (b) `sekimore.yml` and `Dockerfile` at the root; (c) today's `.devcontainer/config/config.yml` | (a): one folder to recognise, no clash with the app's own Dockerfile |
| 2 | Which VM the short name means | (a) `<project>` is the agent VM, `<project>.human` the human VM; (b) both spelled out, `<project>.agent` and `<project>.human`; (c) `<project>` is the human VM | (a): the default lands where rights are fewest, and ssh names match the service URLs |
| 3 | `ssh` to a stopped project | (a) starts it; (b) prints the command to start it | (a): one step. It still refuses when the project does not fit in memory |
| 4 | Running VMs at an update | (a) ask once, restart them now; (b) install now, each VM moves at its own next restart; (c) wait until everything is stopped | (a): one version at any time is the selling point. (b) keeps two versions alive |
| 5 | A project whose approved rules the app cannot read (after going back) | (a) it does not start; (b) it runs on its last approval the app can read; (c) it runs with no network | (a): simplest to explain. (b) silently brings old rules back |
| 6 | The same secret name in two projects | (a) one shared value, with a per-project value on request; (b) always per project; (c) always shared | (a): rotate once, and still a way out |
| 7 | Where secret values are stored | (a) OS keychain, and a file readable only by the user where there is none; (b) always a file next to the host config | (a) |
| 8 | May a secret value ever enter a VM (for example as an environment variable of a compose service) | (a) never; (b) the human VM only, when the file says so and you approve it; (c) either VM | (a) for the first version. Dev-only values belong in the repo's own `.env` |
| 9 | A repo without `.sekimore/` | (a) write starter files, uncommitted; (b) run on built-in defaults and write nothing; (c) ask each time | (a): the next teammate gets the same environment once the files are committed |
| 10 | Is `.git` kept in step between the agent VM and the human VM | (a) yes, with hooks off in the human VM; (b) no: the human VM fetches from the agent VM as a git remote | (a): a branch the agent made can be pushed by the person with no extra step. To a host folder: never |
| 11 | VS Code extensions for the dev container | (a) nothing new: the repo's `.vscode/extensions.json` recommendations; (b) a short `extensions:` list in `config.yml` | (a): no new setting, and no second place for the same list |
| 12 | A project that does not fit in memory | (a) refuse and name the ways out; (b) offer to stop the project idle longest; (c) allow overcommit | (a) |
| 13 | The project a command acts on | (a) always named; (b) taken from the current folder when it is a synced project folder | (a): no hidden state. Shell completion keeps it short |
| 14 | A secret already on this computer, named by a new project with a new destination | (a) flagged at approval, as in the mock; (b) a value is bound to the destinations approved so far, and a new one needs the value typed again; (c) no special handling | (b): a quick `y` cannot send an existing secret somewhere new. The mock shows (a) |
| 15 | The human VM's service names | (a) beside the agent's: `<svc>.<project>.human.localhost`; (b) under them: `<svc>.human.<project>.localhost` | (a): with (b) a page from the agent VM can set a cookie the human VM's service receives |
| 16 | One `approve` when several things wait (rules, the Dockerfile, a paused mass delete) | (a) all shown, one question; (b) one question per kind | (b) when a mass delete is among them, (a) otherwise: a delete should not ride along with a rule change. The mock shows (a) |
| 17 | What `add` clones with, before any rule is approved | (a) the host fetches the repo with the person's own git credentials and hands it to the VM; (b) the VM clones through the gateway with only the git host open | (a): nothing is open before the approval |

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
