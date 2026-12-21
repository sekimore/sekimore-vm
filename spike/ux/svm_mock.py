#!/usr/bin/env python3
"""sekimore-vm UX mock (Issue #18). Python stdlib only, no VMs.

It keeps fake state in one JSON file under $SEKIMORE_VM_MOCK_HOME (default: a folder in the
system temp dir) and prints what the real app would print, so a person can walk the journeys
of README.md and say where it is confusing.

    python3 svm_mock.py demo          play every journey in order, on a fresh state
    python3 svm_mock.py reset         forget the fake state
    python3 svm_mock.py <command>     any sekimore-vm command (status, add, approve, ...)
    python3 svm_mock.py mock ...      mock only: stands for things outside the app
        mock ssh <host>                   `ssh <host>` from the host
        mock in <project> <command ...>   a command typed in the agent's dev container
        mock in <project>.human <command ...>   the same, in the human VM
        mock edit <project> --allow D | --allow-url U | --schema N | --port NAME=N |
                             --secret-to NAME=HOST | --dockerfile LINE
                                          the AI or a teammate changes a file in the repo
        mock agent-work <project>         the agent prepares something for the person
        mock mass-delete <project>        the agent deletes many files at once
        mock show <project>               the project's files as the mock holds them
        mock release <version>            a new version of the app is published
        mock break <version>              that version's gateway will fail to start
        mock folder-gone <project>        the synced host folder was moved or deleted

Project files are held as data, not parsed from YAML (the stdlib has no YAML reader):
change them with `mock edit`.
"""
import copy
import getpass
import hashlib
import io
import json
import os
import re
import shutil
import sys
import tempfile

# What each app version can read. A real app has this built in; the list of released
# versions and what they read comes with the update check.
APPS = {
    "0.4.0": {"schemas": (1, 1), "host_format": 1, "rules": ["deb.debian.org"]},
    "0.5.0": {"schemas": (1, 2), "host_format": 2, "rules": ["deb.debian.org", "security.debian.org"]},
    "0.5.1": {"schemas": (1, 2), "host_format": 2, "rules": ["deb.debian.org", "security.debian.org"]},
}
# "rules" are the gateway's built-in rules: they belong to the app and change with it. No
# project file repeats them. The same goes for APP_LAYER, which the app puts on top of every
# dev container at build time without the project's Dockerfile mentioning it.
APP_LAYER = "sshd, docker, sync agent"
# Everything the app owns has the app's version and moves with it in one update.
OWNED = "the app, VM base image, gateway image, vfkit, gvproxy, the sync agent in the VMs"
FEATURES = {"allow_urls": 2}  # config.yml key -> the schema that introduced it
GATEWAY_MEMORY = 1
HUMAN_MEMORY = 1
HOST_CONFIG = "~/.config/sekimore-vm/config.toml"
RULES_FILE = ".sekimore/config.yml"
ENV_FILE = ".sekimore/Dockerfile"
LISTEN = 8800
NAME_RE = re.compile(r"^[a-z0-9][a-z0-9-]{0,30}$")
RESERVED = ("gateway", "human", "all")

# The repos the mock knows, by the last part of the git URL. Anything else gets "other".
REPOS = {
    "shop": {
        "config": {
            "schema": 1,
            "base_images": ["debian:13"],
            "allow_domains": ["github.com", "registry.npmjs.org"],
            "secrets": {"npm_token": {"to": "registry.npmjs.org", "header": "Authorization", "wire": "agent"}},
            "ports": {"admin": 9000},
        },
        "dockerfile": ["FROM debian:13", "RUN apt-get update && apt-get install -y git nodejs npm"],
        "compose": {"web": 3000, "db": None},
    },
    "blog": {
        "config": {
            "schema": 1,
            "base_images": ["debian:13"],
            "allow_domains": ["github.com", "registry.npmjs.org"],
            "human": {"allow_domains": ["deploy.example.com"]},
            "secrets": {
                "npm_token": {"to": "registry.npmjs.org", "header": "Authorization", "wire": "agent"},
                "deploy_token": {"to": "deploy.example.com", "header": "Authorization", "wire": "human"},
            },
            "ports": {},
        },
        "dockerfile": ["FROM debian:13", "RUN apt-get update && apt-get install -y git hugo"],
        "compose": {"web": 3000},
    },
}
# A repo without .sekimore/ gets no file written into it: it runs on what the app brings.
NO_FILES = {"config": {"schema": 1, "base_images": [], "allow_domains": [], "secrets": {}, "ports": {}},
            "dockerfile": [], "compose": {}}


class Refuse(Exception):
    """The command says why it did nothing and exits 1."""


def say(*lines):
    for line in lines:
        print(line)


# ---- state -------------------------------------------------------------------------------

def home():
    return os.environ.get("SEKIMORE_VM_MOCK_HOME") or os.path.join(tempfile.gettempdir(), "sekimore-vm-mock")


def load():
    path = os.path.join(home(), "state.json")
    if os.path.exists(path):
        with open(path, encoding="utf-8") as f:
            return json.load(f)
    return {
        "app": "0.4.0",
        "previous": None,
        "released": ["0.4.0"],
        "broken": [],
        "skipped": [],          # versions that failed their health check here
        "hold": None,           # the version the person went back from: automatic updates wait for a newer one
        "rolled_back_from": None,
        "gateway": "stopped",
        "setup_done": False,
        "host": {
            "format": 1,
            "limits": {"memory": 16},
            "defaults": {"memory": 4, "cpus": 2},
            "projects": {},
            "ceiling": {"deny_domains": []},
            "updates": {"auto": True},
            "kept": [],
        },
        "secrets": {},
        "projects": {},
    }


def save(st):
    os.makedirs(home(), exist_ok=True)
    tmp = os.path.join(home(), "state.json.tmp")
    with open(tmp, "w", encoding="utf-8") as f:
        json.dump(st, f, indent=1, sort_keys=True)
    os.replace(tmp, os.path.join(home(), "state.json"))


# ---- small helpers -----------------------------------------------------------------------

def hid(obj):
    return hashlib.sha256(json.dumps(obj, sort_keys=True).encode()).hexdigest()[:7]


def ver(v):
    return tuple(int(x) for x in v.split("."))


def reads(st, version=None):
    lo, hi = APPS[version or st["app"]]["schemas"]
    return "schema %d" % lo if lo == hi else "schemas %d-%d" % (lo, hi)


def max_schema(st):
    return APPS[st["app"]]["schemas"][1]


def first_app_reading(st, schema):
    """The oldest released version that reads this schema, or None."""
    for v in sorted(st["released"], key=ver):
        lo, hi = APPS[v]["schemas"]
        if lo <= schema <= hi:
            return v
    return None


def newest(st):
    return max(st["released"], key=ver)


def pending(st, manual=False):
    """The version to move to: the newest release above this one that did not fail here.
    By itself the app also stays below a version the person went back from."""
    floor = ver(st["app"]) if manual or not st["hold"] else max(ver(st["app"]), ver(st["hold"]))
    newer = [v for v in st["released"] if ver(v) > floor and v not in st["skipped"]]
    return max(newer, key=ver) if newer else None


def switch(st, target):
    cur = st["app"]
    if APPS[cur]["host_format"] != APPS[target]["host_format"] and ver(target) > ver(cur):
        st["host"]["kept"].append("config.toml.%s" % cur)
    st["host"]["format"], st["app"], st["previous"] = APPS[target]["host_format"], target, cur
    st["rolled_back_from"] = None


def update_itself(st):
    """Called where no running work is cut: before a project starts, and when the last one stops."""
    target = pending(st) if st["host"]["updates"]["auto"] else None
    if not target:
        return
    if target in st["broken"]:
        st["skipped"].append(target)
        say("sekimore-vm %s did not pass its health check: staying on %s. %s is skipped." % (target, st["app"], target))
        return
    say("sekimore-vm updated itself: %s -> %s. To go back: sekimore-vm update --rollback" % (st["app"], target))
    switch(st, target)


def update_note(st):
    target = pending(st, manual=True)
    if target and st["host"]["updates"]["auto"] and target == pending(st):
        return "%s downloaded: used from the next start" % target
    if target:
        why = "you went back to this version" if st["hold"] else "automatic updates are off"
        return "%s is out (%s): sekimore-vm update" % (target, why)
    failed = [v for v in st["skipped"] if ver(v) > ver(st["app"])]
    return "up to date; %s failed its health check here and is skipped" % failed[-1] if failed else "up to date"


def gb(text):
    m = re.match(r"^(\d+)[gG]?$", str(text))
    if not m or int(m.group(1)) < 1:
        raise Refuse("%s: not a size. Write it in G, like 8G." % text)
    return int(m.group(1))


def whole(text):
    if not re.match(r"^[1-9]\d{0,3}$", str(text)):
        raise Refuse("%s: not a number (1 or more)." % text)
    return int(text)


def pair(text):
    """NAME=VALUE from a mock option."""
    if text.count("=") != 1 or not all(text.split("=")):
        raise Refuse("(mock) %s: write it as NAME=VALUE." % text)
    return text.split("=")


def setting(st, name, key):
    """(value, where it comes from) for a per-project host setting."""
    own = st["host"]["projects"].get(name, {})
    if key in own:
        return own[key], "host config [projects.%s]" % name
    return st["host"]["defaults"][key], "host config [defaults]"


def project(st, name):
    if name not in st["projects"]:
        known = ", ".join(sorted(st["projects"])) or "none yet"
        raise Refuse("%s: no such project. Projects: %s." % (name, known))
    return st["projects"][name]


def flag(args, name, takes_value=False):
    """Pop --name (and its value) from args."""
    if name not in args:
        return None if takes_value else False
    i = args.index(name)
    args.pop(i)
    if not takes_value:
        return True
    if i >= len(args):
        raise Refuse("%s needs a value." % name)
    return args.pop(i)


def ask(prompt):
    """A question on one line. When stdin is not a terminal the answer is echoed, so a
    transcript reads like the terminal did."""
    sys.stdout.write(prompt)
    sys.stdout.flush()
    answer = sys.stdin.readline()
    if not sys.stdin.isatty():
        sys.stdout.write(answer.strip() + "\n")
    return answer.strip()


def ask_hidden(prompt):
    if sys.stdin.isatty():
        return getpass.getpass(prompt)
    sys.stdout.write(prompt + "\n")
    return sys.stdin.readline().strip()


def table(head, rows):
    widths = [max(len(str(r[i])) for r in [head] + rows) for i in range(len(head))]
    for r in [head] + rows:
        say("  ".join(str(c).ljust(w) for c, w in zip(r, widths)).rstrip())


# ---- rules, approvals, secrets -----------------------------------------------------------

def rules_of(config):
    """The part of config.yml that needs approval. Port names do not: they cannot widen access."""
    return {k: v for k, v in config.items() if k != "ports"}


def rule_lines(config):
    lines = ["image   %s  (base image)" % i for i in config.get("base_images", [])]
    lines += ["allow   %s" % d for d in config.get("allow_domains", [])]
    lines += ["allow   %s  (this URL prefix only)" % u for u in config.get("allow_urls", [])]
    lines += ["allow   %s  (human VM only)" % d for d in config.get("human", {}).get("allow_domains", [])]
    for n, s in sorted(config.get("secrets", {}).items()):
        lines.append("secret  %s -> %s (%s header, %s wire)" % (n, s["to"], s["header"], s["wire"]))
    return lines


def secret_key(st, name, secret):
    """Where the value comes from: the project's own, then the shared one."""
    for key in ("%s/%s" % (name, secret), secret):
        if key in st["secrets"]:
            return key
    return None


def running_config(p):
    """What the gateway runs: the approved copy. Before any approval, the file says what will be needed."""
    return p["approved"]["config"] if p["approved"] else p["config"]


def missing_secrets(st, name):
    return [s for s in sorted(running_config(st["projects"][name]).get("secrets", {})) if not secret_key(st, name, s)]


def users_of(st, secret):
    return [n for n in st["projects"] if secret in running_config(st["projects"][n]).get("secrets", {})]


def schema_needed(config):
    """The schema the file really needs: what it says, or more when it uses a newer key."""
    return max([config["schema"]] + [since for key, since in FEATURES.items() if key in config])


def rules_state(st, p):
    hi = max_schema(st)
    if p["approved"] and p["approved"]["config"]["schema"] > hi:
        return "blocked"
    if schema_needed(p["config"]) > hi:
        return "newer"
    if not p["approved"]:
        return "none"
    if p["approved"]["id"] != hid(rules_of(p["config"])):
        return "changed"
    return "ok"


def env_pending(p):
    """The Dockerfile differs from the one reviewed for the human VM."""
    return hid(p["dockerfile"]) != (p["human_env"] or {}).get("id")


def update_hint(st, schema):
    v = first_app_reading(st, schema)
    if v and ver(v) > ver(st["app"]):
        return "sekimore-vm update", "(%s can read it)" % v
    return None, "no released app reads schema %d yet: ask who changed the file" % schema


def check_readable(st, name, p):
    """Fail closed: an app never applies a file it does not fully understand."""
    cfg, need = p["config"], schema_needed(p["config"])
    if need <= max_schema(st):
        return
    if cfg["schema"] > max_schema(st):
        what = "is schema %d; this app (%s) reads %s." % (cfg["schema"], st["app"], reads(st))
    else:
        key = [k for k, since in FEATURES.items() if k in cfg and since == need][0]
        what = "uses `%s:`, which this app (%s) does not know." % (key, st["app"])
    keeps = "Nothing changed: %s keeps its approved rules." % name if p["approved"] else "Nothing is approved: %s has no network." % name
    cmd, why = update_hint(st, need)
    raise Refuse("%s: %s %s\n  %s\n  %s" % (name, RULES_FILE, what, "%s  %s" % (cmd, why) if cmd else why, keeps))


def approve(st, name, yes=False, first=False):
    """Show everything that waits for approval in this project, ask once. True when approved."""
    p = project(st, name)
    check_readable(st, name, p)
    cfg = p["config"]
    need = schema_needed(cfg)
    bump = need > cfg["schema"]
    new_cfg = dict(cfg, schema=need)
    state = rules_state(st, p)
    want_rules = state in ("none", "changed", "blocked")
    want_env = env_pending(p)
    paused = p["paused"]
    if not want_rules and not want_env and not paused:
        say("%s: nothing to approve." % name)
        return True
    if bump:
        key = [k for k, since in FEATURES.items() if k in cfg and since == need][0]
        say("%s: %s uses `%s:`, which needs schema %d. Change to the file:" % (name, RULES_FILE, key, need),
            "  - schema: %d" % cfg["schema"], "  + schema: %d" % need,
            "  Teammates then need sekimore-vm %s or newer. You commit the file; the app does not." % first_app_reading(st, need))
    if want_rules:
        old_cfg = p["approved"]["config"] if p["approved"] else {}
        old, new = rule_lines(old_cfg), rule_lines(new_cfg)
        say("%s: %s (schema %d), rules for the gateway:" % (name, RULES_FILE, need))
        if old_cfg and old_cfg["schema"] != need and not bump:
            say("  schema %d -> %d  (teammates need sekimore-vm %s or newer)" % (old_cfg["schema"], need, first_app_reading(st, need)))
        denied = st["host"]["ceiling"]["deny_domains"]
        for line in new:
            if line in old:
                continue
            if line.startswith("allow") and line.split()[1] in denied:
                say("  ! %s  (over your ceiling: stays blocked)" % line)
            elif line.startswith("secret") and secret_key(st, name, line.split()[1]):
                s, to = line.split()[1], line.split()[3]
                others = sorted({running_config(q)["secrets"][s]["to"] for n, q in st["projects"].items()
                                 if n != name and s in running_config(q).get("secrets", {})} - {to})
                if others:
                    say("  ! %s" % line, "      %s is already set on this computer, and other projects send it to %s only. Check this destination." % (s, ", ".join(others)))
                else:
                    say("  + %s  (already set on this computer)" % line)
            else:
                say("  + %s" % line)
        for line in old:
            if line not in new:
                say("  - %s" % line)
        if not new and not old:
            say("  (nothing allowed)")
    if want_env:
        old = (p["human_env"] or {}).get("lines", [])
        say("%s: %s, environment for the human VM (checks: ok):" % (name, ENV_FILE))
        for line in p["dockerfile"]:
            if line not in old:
                say("  + %s" % line)
        for line in old:
            if line not in p["dockerfile"]:
                say("  - %s" % line)
    if paused:
        say("%s: sync is paused: the agent's side deleted %d files under %s." % (name, paused["count"], paused["where"]),
            "  Approving deletes them in the human VM and on the host too (they go to the sync history).",
            "  To bring them back instead: sekimore-vm approve %s --restore" % name)
    question = "Write the file and approve? [y/N] " if bump else "Approve? [y/N] "
    if not yes and ask(question).lower() not in ("y", "yes"):
        if paused and not want_rules and not want_env:
            say("%s: not approved. Sync stays paused; nothing is deleted anywhere else." % name)
        elif p["approved"]:
            say("%s: not approved. It keeps rules %s." % (name, p["approved"]["id"]))
        else:
            say("%s: not approved. It has no network until: sekimore-vm approve %s" % (name, name))
        return False
    if bump:
        cfg["schema"] = need
        p["changed_files"] = max(1, p["changed_files"])
    if want_rules:
        p["approved"] = {"id": hid(rules_of(cfg)), "config": copy.deepcopy(rules_of(cfg))}
        live = "" if first or p["vm"] != "running" else ", in effect now (no restart)"
        say("%s: rules %s approved%s" % (name, p["approved"]["id"], live))
    if want_env:
        p["human_env"] = {"id": hid(p["dockerfile"]), "lines": list(p["dockerfile"])}
        say("%s: Dockerfile %s approved for the human VM%s" % (name, p["human_env"]["id"], "" if first else " (used at its next start)"))
    if paused:
        p["paused"] = None
        say("%s: %d deletes applied everywhere; sync runs again" % (name, paused["count"]))
    return True


# ---- VMs and the shared memory limit -----------------------------------------------------

def memory_users(st):
    users = [("gateway", GATEWAY_MEMORY)] if st["gateway"] == "running" else []
    for n, p in st["projects"].items():
        if p["vm"] == "running":
            users.append((n, setting(st, n, "memory")[0]))
        if p["human"] == "running":
            users.append((n + " (human)", HUMAN_MEMORY))
    return users


def fit(st, who, need):
    """Refuse when `need` more G would pass limits.memory. Nothing is stopped for the person."""
    users = memory_users(st)
    limit = st["host"]["limits"]["memory"]
    extra = need + (0 if st["gateway"] == "running" else GATEWAY_MEMORY)
    free = limit - sum(m for _, m in users)
    if extra <= free:
        return
    lines = ["%s: does not fit. It needs %dG; %dG of %dG is free (limits.memory)." % (who, need, free, limit),
             "  running: " + ", ".join("%s %dG" % u for u in users),
             "  make room:        sekimore-vm stop <project>",
             "  or raise the cap: sekimore-vm set limits.memory %dG" % (limit + extra - free)]
    raise Refuse("\n".join(lines))


def start(st, name, quiet=False):
    p = project(st, name)
    if p["vm"] == "running":
        say("%s: already running." % name)
        return
    update_itself(st)
    if rules_state(st, p) == "blocked":
        schema = p["approved"]["config"]["schema"]
        cmd, why = update_hint(st, schema)
        raise Refuse("%s: not started. Its approved rules are schema %d; this app (%s) reads %s.\n"
                     "  %s\n  or put the file back to a schema this app reads, then: sekimore-vm approve %s" % (
                         name, schema, st["app"], reads(st), "%s  %s" % (cmd, why) if cmd else why, name))
    mem = setting(st, name, "memory")[0]
    fit(st, name, mem)
    st["gateway"] = "running"
    new_env = p["env"] is not None and p["env"] != hid(p["dockerfile"])
    p["vm"], p["env"], p["restart_pending"], p["on"], p["resume"] = "running", hid(p["dockerfile"]), False, st["app"], False
    if not quiet:
        say("%s: running (%dG, %d CPU)%s" % (name, mem, setting(st, name, "cpus")[0],
                                             ", dev container from the new Dockerfile" if new_env else ""))
        if not p["approved"]:
            say("%s: no rules approved, so no network: sekimore-vm approve %s" % (name, name))


def stop(st, name):
    p = project(st, name)
    if p["vm"] != "running" and p["human"] != "running":
        say("%s: already stopped." % name)
        return
    p["vm"] = p["human"] = "stopped"
    p["compose_up"] = p["compose_up_human"] = False
    say("%s: stopped (its disk stays)" % name)


def idle(st):
    return not any(p["vm"] == "running" or p["human"] == "running" for p in st["projects"].values())


def stop_gateway_if_idle(st):
    if not idle(st):
        return
    if st["gateway"] == "running":
        st["gateway"] = "stopped"
        say("gateway: stopped (no project is running)")
    update_itself(st)


# ---- commands ----------------------------------------------------------------------------

def doctor(st):
    """The checks of `setup` and `doctor`. True when all pass."""
    v = st["app"]
    ok = st["setup_done"]
    say("  ok  virtualization: available to this user, no admin rights needed",
        "  ok  bundled with the app: vfkit, gvproxy (same version, %s)" % v,
        "  %s  images: VM base %s, gateway %s" % ("ok", v, v) if ok else "  !!  images: not downloaded yet: sekimore-vm setup",
        "  ok  ssh: key present, Include line at the top of ~/.ssh/config" if ok else "  !!  ssh: no Include line yet: sekimore-vm setup",
        "  ok  browser: *.localhost names resolve to this computer")
    return ok


def setup(st):
    say("First run: fetching what the app runs (once; no admin rights):",
        "  VM base image   182 MB  done in 14 s",
        "  gateway image   241 MB  done in 19 s",
        "ssh: made a key for this computer and added one line at the top of ~/.ssh/config:",
        "  Include ~/.config/sekimore-vm/ssh_config",
        "limits.memory = %dG (half of this computer's memory): all VMs together stay under it." % st["host"]["limits"]["memory"],
        "Checks:")
    st["setup_done"] = True
    doctor(st)


def cmd_setup(st, args):
    if st["setup_done"]:
        say("Already set up. Checks:")
        doctor(st)
    else:
        setup(st)
    say("Ready. Add a project: sekimore-vm add <git-url | folder | new-name>")


def cmd_doctor(st, args):
    say("sekimore-vm %s" % st["app"])
    if not doctor(st):
        raise Refuse("Not ready.")
    say("All good.")


def cmd_version(st, args):
    say("sekimore-vm %s (reads project config %s)" % (st["app"], reads(st)))


def next_steps(st, name):
    p = st["projects"][name]
    steps, state = [], rules_state(st, p)
    if state in ("blocked", "newer"):
        schema = p["approved"]["config"]["schema"] if state == "blocked" else p["config"]["schema"]
        cmd, why = update_hint(st, schema)
        steps.append(cmd or why)
    if state in ("none", "changed") or (env_pending(p) and state == "ok"):
        steps.append("sekimore-vm approve %s" % name)
    steps += ["sekimore-vm secret set %s" % s for s in missing_secrets(st, name)]
    if p["paused"] and "sekimore-vm approve %s" % name not in steps:
        steps.append("sekimore-vm approve %s" % name)
    if p["vm"] == "running" and (p["restart_pending"] or p["env"] != hid(p["dockerfile"])):
        steps.append("sekimore-vm restart %s" % name)
    if p["folder_gone"]:
        steps.append("sekimore-vm set %s.folder <path>" % name)
    return steps


def cmd_status(st, args):
    head = "sekimore-vm %s, %s." % (st["app"], update_note(st))
    if not st["projects"]:
        say(head, "No projects yet. Add one: sekimore-vm add <git-url | folder | new-name>" if st["setup_done"]
            else "Not set up yet: sekimore-vm setup")
        return
    used = sum(m for _, m in memory_users(st))
    say("%s Memory: %dG of %dG in use." % (head, used, st["host"]["limits"]["memory"]))
    rows = []
    for name in st["projects"]:
        p = st["projects"][name]
        state = rules_state(st, p)
        rid = p["approved"]["id"] if p["approved"] else ""
        only_app = state == "ok" and not rule_lines(p["approved"]["config"])
        rules = "app rules only" if only_app else {"ok": "approved " + rid, "changed": rid + ", file changed", "none": "none approved",
                 "newer": (rid + ", " if rid else "") + "file needs a newer app",
                 "blocked": "blocked: needs a newer app"}[state]
        if p["env"] != hid(p["dockerfile"]):
            env = "new image ready" if p["vm"] == "running" else "new image at next start"
        else:
            env = "current" if p["dockerfile"] else "app default"
        if env_pending(p):
            env += "; human VM: review"
        if p["paused"]:
            env += "; sync paused"
        vm = p["vm"] + (" +human" if p["human"] == "running" else "")
        if p["vm"] == "running" and p["on"] != st["app"]:
            vm += " (on %s)" % p["on"]
        steps = next_steps(st, name) or ["-"]
        rows.append((name, p["short"], vm, rules, env, steps[0]))
        rows += [("", "", "", "", "", s) for s in steps[1:]]
    table(("PROJECT", "FROM", "VM", "RULES", "ENV", "NEXT"), rows)


def cmd_add(st, args):
    name, branch = flag(args, "--name", True), flag(args, "--branch", True) or "main"
    yes = flag(args, "--yes")
    if len(args) != 1:
        raise Refuse("usage: sekimore-vm add <git-url | folder | new-name> [--name NAME] [--branch BRANCH]")
    src = args[0]
    if NAME_RE.match(src):
        kind, base = "new", src
    elif src[0] in "/~.":
        kind, base = "folder", os.path.basename(src.rstrip("/")).lower()
    else:
        kind, base = "git", re.sub(r"\.git$", "", re.split(r"[/:]", src.rstrip("/"))[-1]).lower()
    name = name or base
    if not NAME_RE.match(name) or name in RESERVED:
        raise Refuse("%s: not usable as a project name (a-z, 0-9 and -; it becomes part of host names and URLs).\n"
                     "  sekimore-vm add %s --name <name>" % (name, src))
    if name in st["projects"]:
        q = st["projects"][name]
        raise Refuse("%s: already a project here (%s).\n  For a second copy, give it its own name:\n"
                     "  sekimore-vm add %s --name %s-2" % (name, q["from"], src, name))
    if not st["setup_done"]:
        setup(st)
    has_files = kind == "git" and base in REPOS
    repo = copy.deepcopy(REPOS[base] if has_files else NO_FILES)
    origin = {"git": "%s, branch %s" % (src, branch), "folder": "folder %s" % src, "new": "new here"}[kind]
    path = re.sub(r"\.git$", "", re.split(r"[:/]", src.split("://")[-1], maxsplit=1)[-1])
    short = {"git": "%s @%s" % (path, branch), "folder": src, "new": "(new here)"}[kind]
    p = {"from": origin, "short": short, "vm": "stopped", "human": "stopped", "config": repo["config"],
         "dockerfile": repo["dockerfile"], "compose": repo["compose"], "compose_up": False, "compose_up_human": False,
         "approved": None, "human_env": None, "env": None, "restart_pending": False, "paused": None,
         "changed_files": 0, "folder_gone": False, "on": None, "resume": False}
    st["projects"][name] = p
    if kind == "git":
        say("%s: cloned %s (branch %s) onto a new VM disk" % (name, src, branch))
    elif kind == "folder":
        st["host"]["projects"].setdefault(name, {})["folder"] = src
        say("%s: copied %s onto a new VM disk; the two are kept in step from now on" % (name, src))
    else:
        say("%s: new empty project (git init) on a new VM disk" % name)
    if not has_files:
        # nothing to see, so nothing to ask: the app's own parts are all there is
        p["approved"] = {"id": hid(rules_of(p["config"])), "config": copy.deepcopy(rules_of(p["config"]))}
        p["human_env"] = {"id": hid([]), "lines": []}
        say("%s: no .sekimore/ there, and nothing is written into it. It runs on what the app brings:" % name,
            "  the default environment, and the built-in rules (%s)." % ", ".join(APPS[st["app"]]["rules"]),
            "  For more, the project adds its own %s or %s." % (RULES_FILE, ENV_FILE))
    else:
        try:
            approve(st, name, yes=yes, first=True)
        except Refuse as e:
            say(str(e))
    # no value is asked for a destination that was not approved
    for s in missing_secrets(st, name) if p["approved"] else []:
        value = "" if yes else ask_hidden("%s: secret %s is not on this computer. Value (not shown; Enter to skip): " % (name, s))
        if value:
            st["secrets"][s] = value
            say("%s: secret %s saved in the keychain" % (name, s))
        else:
            say("%s: secret %s is missing: sekimore-vm secret set %s" % (name, s, s))
    try:
        start(st, name, quiet=True)
        say("%s: built the dev container: %s" % (name, "%s, then the app's layer (%s)" % (ENV_FILE, APP_LAYER) if p["dockerfile"]
                                                 else "the app's default environment"),
            "%s: running (%dG, %d CPU)" % (name, setting(st, name, "memory")[0], setting(st, name, "cpus")[0]))
    except Refuse as e:
        say(str(e), "%s: added, but stopped. When there is room: sekimore-vm start %s" % (name, name))
    say("Get in: ssh %s.sekimore   or   sekimore-vm code %s" % (name, name))


def cmd_approve(st, args):
    yes, restore = flag(args, "--yes"), flag(args, "--restore")
    if len(args) != 1:
        raise Refuse("usage: sekimore-vm approve <project> [--restore]")
    if restore:
        p = project(st, args[0])
        if not p["paused"]:
            raise Refuse("%s: sync is not paused, nothing to restore." % args[0])
        say("%s: %d files under %s are back in the agent VM; sync runs again" % (args[0], p["paused"]["count"], p["paused"]["where"]))
        p["paused"] = None
        return
    approve(st, args[0], yes=yes)


def cmd_start(st, args):
    if len(args) != 1:
        raise Refuse("usage: sekimore-vm start <project>")
    start(st, args[0])


def cmd_stop(st, args):
    names = list(st["projects"]) if flag(args, "--all") else args
    if not names:
        raise Refuse("usage: sekimore-vm stop <project> | --all")
    for n in names:
        stop(st, n)
    stop_gateway_if_idle(st)


def cmd_restart(st, args):
    if len(args) != 1:
        raise Refuse("usage: sekimore-vm restart <project>")
    p = project(st, args[0])
    human = p["human"]
    p["vm"] = p["human"] = "stopped"
    p["compose_up"] = p["compose_up_human"] = False
    start(st, args[0])
    p["human"] = human


def cmd_rename(st, args):
    if len(args) != 2:
        raise Refuse("usage: sekimore-vm rename <project> <new-name>")
    old, new = args
    p = project(st, old)
    if not NAME_RE.match(new) or new in RESERVED or new in st["projects"]:
        raise Refuse("%s: not usable as a project name, or already taken." % new)
    if p["vm"] == "running" or p["human"] == "running":
        raise Refuse("%s: stop it first (its host names and URLs change): sekimore-vm stop %s" % (old, old))
    st["projects"] = {(new if k == old else k): v for k, v in st["projects"].items()}
    if old in st["host"]["projects"]:
        st["host"]["projects"][new] = st["host"]["projects"].pop(old)
    for key in [k for k in st["secrets"] if k.startswith(old + "/")]:
        st["secrets"][new + key[len(old):]] = st["secrets"].pop(key)
    say("%s is now %s: ssh %s.sekimore, http://<name>.%s.localhost:%d/" % (old, new, new, new, LISTEN),
        "Its disk, approvals, settings and secrets came along.")


def removal_notes(st, name):
    p = st["projects"][name]
    notes = ["  not pushed: %d changed file%s" % (p["changed_files"], "" if p["changed_files"] == 1 else "s")] if p["changed_files"] else []
    doomed = []
    for key in sorted(st["secrets"]):
        if key.startswith(name + "/"):
            notes.append("  secret %s (this project's own value): deleted" % key.split("/", 1)[1])
            doomed.append(key)
        elif "/" not in key and name in users_of(st, key):
            others = [n for n in users_of(st, key) if n != name]
            if others:
                notes.append("  secret %s: kept, still used by %s" % (key, ", ".join(others)))
            else:
                notes.append("  secret %s: deleted, nothing else uses it" % key)
                doomed.append(key)
    folder = st["host"]["projects"].get(name, {}).get("folder")
    if folder:
        notes.append("  host folder %s: kept, no longer synced" % folder)
    return notes, doomed


def cmd_remove(st, args):
    yes = flag(args, "--yes")
    names = list(st["projects"]) if flag(args, "--all") else args
    if not names or (len(args) != 1 and names == args):
        raise Refuse("usage: sekimore-vm remove <project> | --all")
    doomed = []
    for n in names:
        project(st, n)
        say("%s: this deletes its VMs and its disk, the work folder included." % n)
        notes, keys = removal_notes(st, n)
        say(*notes)
        doomed += keys
    word = names[0] if len(names) == 1 else "remove-all"
    what = "the project name" if len(names) == 1 else "remove-all"
    if not yes and ask("Type %s to remove %s: " % (what, "it" if len(names) == 1 else "%d projects" % len(names))) != word:
        say("Nothing removed.")
        return
    for n in names:
        del st["projects"][n]
        st["host"]["projects"].pop(n, None)
        say("%s: removed" % n)
    # a shared secret goes only when no remaining project uses it
    for key in set(doomed):
        if "/" in key or not users_of(st, key):
            st["secrets"].pop(key, None)
    stop_gateway_if_idle(st)


def cmd_secret(st, args):
    proj = flag(args, "--project", True)
    if proj:
        project(st, proj)
    if args[:1] == ["ls"] and len(args) == 1:
        names = sorted({s for n in st["projects"] for s in running_config(st["projects"][n]).get("secrets", {})} |
                       {k.split("/")[-1] for k in st["secrets"]})
        if not names:
            say("No secrets, and no project asks for one.")
            return
        rows = []
        for s in names:
            users = users_of(st, s)
            own = [n for n in users if "%s/%s" % (n, s) in st["secrets"]]
            if s in st["secrets"]:
                have = "yes"
            elif users and len(own) == len(users):
                have = "yes"
            else:
                have = "no"
            note = "; own value: " + ", ".join(own) if own else ""
            rows.append((s, have, (", ".join(users) or "-") + note))
        table(("SECRET", "SET", "USED BY"), rows)
        return
    if len(args) != 2 or args[0] not in ("set", "rm"):
        raise Refuse("usage: sekimore-vm secret set <name> [--project P] | secret rm <name> [--project P] | secret ls")
    name = args[1]
    key = "%s/%s" % (proj, name) if proj else name
    users = [proj] if proj else [n for n in users_of(st, name) if "%s/%s" % (n, name) not in st["secrets"]]
    used = ", ".join(users) or "no project yet"
    if args[0] == "rm":
        if key not in st["secrets"]:
            raise Refuse("%s: not set." % name)
        del st["secrets"][key]
        if proj:
            back = "the shared value" if name in st["secrets"] else "nothing: it is missing there now"
            say("%s: %s's own value deleted. %s falls back to %s." % (name, proj, proj, back))
        else:
            say("%s: deleted from the keychain. Missing now in: %s." % (name, used))
        return
    value = ask_hidden("Value for %s (not shown, not kept in any file): " % name)
    if not value:
        raise Refuse("%s: empty value, nothing changed." % name)
    replaced = key in st["secrets"]
    st["secrets"][key] = value
    scope = "for %s only" % proj if proj else "shared by every project that names it"
    say("%s: %s in the keychain, %s." % (name, "replaced" if replaced else "saved", scope),
        "Used from the next request by: %s. No restart." % used)


def cmd_set(st, args):
    if len(args) != 2 or "." not in args[0]:
        raise Refuse("usage: sekimore-vm set <project|defaults|limits|ceiling>.<key> <value>")
    (scope, key), value = args[0].split(".", 1), args[1]
    host = st["host"]
    if scope == "limits" and key == "memory":
        host["limits"]["memory"] = gb(value)
        say("limits.memory = %dG (%s). All running VMs together stay under it." % (gb(value), HOST_CONFIG))
    elif scope == "ceiling" and key == "deny_domains":
        host["ceiling"]["deny_domains"] = [d for d in value.split(",") if d]
        say("ceiling.deny_domains = %s (%s). No project file can open these." % (", ".join(host["ceiling"]["deny_domains"]), HOST_CONFIG))
    elif scope == "updates" and key == "auto" and value in ("on", "off"):
        host["updates"]["auto"] = value == "on"
        say("updates.auto = %s (%s). %s" % (value, HOST_CONFIG, "The app updates itself when that cuts no running work."
                                           if value == "on" else "Nothing changes until: sekimore-vm update"))
        if value == "on" and idle(st):
            update_itself(st)
    elif scope == "defaults" and key in ("memory", "cpus"):
        host["defaults"][key] = gb(value) if key == "memory" else whole(value)
        say("defaults.%s = %s (%s). Running VMs take it at their next restart." % (key, value, HOST_CONFIG))
    elif scope in st["projects"] and key in ("memory", "cpus", "folder"):
        own = host["projects"].setdefault(scope, {})
        p = st["projects"][scope]
        if key == "folder":
            own["folder"], p["folder_gone"] = value, False
            say("%s.folder = %s (%s). The work folder is synced there, without .git." % (scope, value, HOST_CONFIG))
            return
        own[key] = gb(value) if key == "memory" else whole(value)
        shown = "%dG" % own[key] if key == "memory" else own[key]
        say("%s.%s = %s (%s)." % (scope, key, shown, HOST_CONFIG))
        if p["vm"] == "running":
            p["restart_pending"] = True
            say("In effect after: sekimore-vm restart %s" % scope)
    else:
        raise Refuse("%s: not a setting. Settings: <project>.memory, <project>.cpus, <project>.folder, "
                     "defaults.memory, defaults.cpus, limits.memory, ceiling.deny_domains, updates.auto (on|off)." % args[0])


def cmd_where(st, args):
    if not 1 <= len(args) <= 2:
        raise Refuse("usage: sekimore-vm where <project> [key]")
    name = args[0]
    p = project(st, name)
    cfg = running_config(p)
    deny = st["host"]["ceiling"]["deny_domains"]
    src = "project: %s, %s" % (RULES_FILE, "approved " + p["approved"]["id"] if p["approved"] else "NOT approved, not in effect")
    rows = [("allow", d, "app %s, built in" % st["app"]) for d in APPS[st["app"]]["rules"]]
    if rules_state(st, p) == "blocked":
        rows.append(("rules", "(the project's are not in effect)", "approved copy is schema %d; this app reads %s" % (cfg["schema"], reads(st))))
    else:
        rows += [("image", i, src) for i in cfg.get("base_images", [])]
        rows += [("allow", d, src + ("; cut by the ceiling" if d in deny else "")) for d in cfg.get("allow_domains", [])]
        rows += [("allow", u + " (URL prefix)", src) for u in cfg.get("allow_urls", [])]
        rows += [("allow", d + " (human VM only)", src) for d in cfg.get("human", {}).get("allow_domains", [])]
        for s, d in sorted(cfg.get("secrets", {}).items()):
            rows.append(("secrets.%s.to" % s, "%s (%s wire)" % (d["to"], d["wire"]), src))
    rows += [("deny", d, "ceiling: host config [ceiling]") for d in deny]
    for s in sorted(cfg.get("secrets", {})):
        key = secret_key(st, name, s)
        rows.append(("secrets.%s" % s, "(set)" if key else "(missing)",
                     "keychain, %s" % ("this project's own value" if key and "/" in key else "shared value") if key else "sekimore-vm secret set %s" % s))
    for n, port in sorted(p["config"].get("ports", {}).items()):
        rows.append(("ports.%s" % n, port, "project: %s (port names need no approval)" % RULES_FILE))
    if p["dockerfile"]:
        rows.append(("environment", "Dockerfile " + hid(p["dockerfile"]), "project: %s" % ENV_FILE))
    else:
        rows.append(("environment", "default", "app %s, built in" % st["app"]))
    rows.append(("environment", APP_LAYER, "app %s, added on top at build" % (p["on"] or st["app"])))
    for key in ("memory", "cpus"):
        v, frm = setting(st, name, key)
        rows.append((key, "%dG" % v if key == "memory" else v, frm))
    folder = st["host"]["projects"].get(name, {}).get("folder")
    rows.append(("folder", folder or "(not synced to the host)", "host config [projects.%s]" % name if folder else "built in"))
    rows.append(("limits.memory", "%dG" % st["host"]["limits"]["memory"], "host config [limits]"))
    if len(args) == 2:
        rows = [r for r in rows if r[0] == args[1] or r[0].startswith(args[1] + ".")]
        if not rows:
            raise Refuse("%s: no such key for %s. List them: sekimore-vm where %s" % (args[1], name, name))
    table(("KEY", "VALUE", "FROM"), rows)
    if len(args) == 1:
        say("Host config: %s" % HOST_CONFIG)


def port_rows(name, p):
    rows, named = [], {v: k for k, v in p["config"].get("ports", {}).items()}
    for up, vm, zone in ((p["compose_up"], "agent", name), (p["compose_up_human"], "human", name + ".human")):
        if not up:
            continue
        for service, port in p["compose"].items():
            if port is None:
                continue
            label = named.get(port)
            frm = "%s ports" % RULES_FILE if label else "compose service %s" % service
            rows.append((label or service, port, vm, frm, "http://%s.%s.localhost:%d/" % (label or service, zone, LISTEN)))
    live = {r[1] for r in rows}
    rows += [(n, port, "-", "%s ports" % RULES_FILE, "(nothing listens)") for port, n in sorted(named.items()) if port not in live]
    return rows


def cmd_port(st, args):
    if len(args) != 2 or args[0] != "ls":
        raise Refuse("usage: sekimore-vm port ls <project>")
    rows = port_rows(args[1], project(st, args[1]))
    if not rows:
        say("%s: nothing listens." % args[1])
        return
    table(("NAME", "PORT", "VM", "FROM", "URL"), rows)


def cmd_open(st, args):
    human = flag(args, "--human")
    if not 1 <= len(args) <= 2:
        raise Refuse("usage: sekimore-vm open <project> [name] [--human]")
    live = [r for r in port_rows(args[0], project(st, args[0])) if r[2] == ("human" if human else "agent")]
    if len(args) == 2:
        live = [r for r in live if r[0] == args[1]]
    if len(live) != 1:
        raise Refuse("%s: %s. See: sekimore-vm port ls %s" % (args[0], "nothing to open" if not live else "more than one, name it", args[0]))
    say("Opening %s in your browser." % live[0][4])


def cmd_code(st, args):
    human = flag(args, "--human")
    if len(args) != 1:
        raise Refuse("usage: sekimore-vm code <project> [--human]")
    project(st, args[0])
    host = args[0] + (".human" if human else "") + ".sekimore"
    say("Opening VS Code, window \"%s [%s]\": code --remote ssh-remote+%s /work" % (args[0], "human" if human else "agent", host))


def cmd_update(st, args):
    to, yes, rollback = flag(args, "--to", True), flag(args, "--yes"), flag(args, "--rollback")
    cur = st["app"]
    if rollback:
        failed = st["rolled_back_from"]
        if failed:
            older = [v for v in st["released"] if ver(v) < ver(cur)]
            say("Already done: %s failed its health check and sekimore-vm went back to %s by itself." % (failed, cur),
                "You are on %s. Nothing changed now." % cur)
            if older:
                say("For an older version, name it: sekimore-vm update --to %s" % max(older, key=ver))
            return
        if not st["previous"]:
            raise Refuse("Nothing to roll back to: no earlier version is kept on this computer.")
        to = st["previous"]
    target = to or pending(st, manual=True) or cur
    if target not in APPS or target not in st["released"]:
        raise Refuse("%s: no such release. Released: %s." % (target, ", ".join(sorted(st["released"], key=ver))))
    stale = [n for n, p in st["projects"].items() if p["vm"] == "running" and p["on"] != target]
    if target == cur and not stale:
        say("sekimore-vm %s is %s." % (cur, "what runs now" if to else "the newest"))
        return
    down = ver(target) < ver(cur)
    hi = APPS[target]["schemas"][1]
    if target == cur:
        say("sekimore-vm %s: some projects still run an older version" % cur)
    else:
        say("sekimore-vm %s -> %s%s" % (cur, target, " (older)" if down else ""),
            "  together, as one version: %s" % OWNED)
        was, now = APPS[cur]["rules"], APPS[target]["rules"]
        diff = ["+ " + d for d in now if d not in was] + ["- " + d for d in was if d not in now]
        if diff:
            say("  the app's built-in rules: %s" % ", ".join(diff))
    plan, rows = {}, []
    if st["gateway"] == "running":
        rows.append(("gateway", "running", "restarts"))
    for n, p in st["projects"].items():
        on = p["vm"] == "running" or p["human"] == "running"
        if p["approved"] and p["approved"]["config"]["schema"] > hi:
            why = "its approved rules are schema %d, %s reads %s" % (p["approved"]["config"]["schema"], target, reads(st, target))
            plan[n] = "stop" if on else "none"
            rows.append((n, p["vm"], "stops: %s. It starts again when the app is updated" % why if on else "will not start: " + why))
        elif on and (target != cur or n in stale):
            plan[n] = "restart"
            rows.append((n, p["vm"], "restarts (about 10 s; ssh and VS Code reconnect)"))
        elif on:
            plan[n] = "none"
            rows.append((n, p["vm"], "already on %s" % target))
        elif p["resume"]:
            plan[n] = "resume"
            rows.append((n, p["vm"], "starts again: it was running when the app went back"))
        else:
            plan[n] = "none"
            note = "nothing now; uses %s at its next start" % target
            if max_schema(st) < schema_needed(p["config"]) <= hi:
                note += "; its config.yml (schema %d) can be read again" % schema_needed(p["config"])
            rows.append((n, p["vm"], note))
    width = max(len(r[0]) for r in rows) if rows else 0
    for r in rows:
        say("  %s  %-7s  %s" % (r[0].ljust(width), r[1], r[2]))
    old_f, new_f = APPS[cur]["host_format"], APPS[target]["host_format"]
    if old_f != new_f:
        say("  host config: format %d -> %d, rewritten in one step; %s" % (
            old_f, new_f, "nothing is lost" if down else "the old one is kept as config.toml.%s" % cur))
    say("  not touched: disks, approvals, secrets, and every file in your projects")
    # going back always asks; going forward asks only when it would cut running work
    question = "Go back to %s? [y/N] " % target if down else "Restart what runs now? [y/N] " if st["gateway"] == "running" else None
    if question and not yes and ask(question).lower() not in ("y", "yes"):
        say("Nothing changed." + ("" if down or not st["host"]["updates"]["auto"] else " %s is used from the next start anyway." % target))
        return
    restarted = [n for n, what in plan.items() if what == "restart"]
    if target in st["broken"]:
        st["skipped"].append(target)
        st["rolled_back_from"] = target
        say("gateway: did not start on %s (no answer to the health check in 30 s)" % target,
            "Went back to %s by itself: you are on %s, and nothing else changed. Running again: %s." % (
                cur, cur, ", ".join(["gateway"] + restarted) if st["gateway"] == "running" else "nothing was running"),
            "%s is skipped; a later version is tried as usual." % target)
        return
    if target != cur:
        switch(st, target)
        st["hold"] = cur if down else None
    for n, what in plan.items():
        p = st["projects"][n]
        if what == "stop":
            p["vm"] = p["human"] = "stopped"
            p["compose_up"] = p["compose_up_human"] = False
            p["resume"] = True
        elif what == "restart":
            p["env"], p["restart_pending"], p["on"] = hid(p["dockerfile"]), False, target
        elif what == "resume":
            try:
                start(st, n, quiet=True)
            except Refuse as e:
                say(str(e))
    if idle(st) and st["gateway"] == "running":
        st["gateway"] = "stopped"
    back = " Automatic updates wait for a version newer than %s." % cur if down else " To go back: sekimore-vm update --rollback" if target != cur else ""
    say("Done: sekimore-vm %s (reads project config %s).%s" % (target, reads(st), back))
    cmd_status(st, [])


# ---- mock only ---------------------------------------------------------------------------

def mock_ssh(st, args):
    if len(args) != 1 or not args[0].endswith(".sekimore"):
        raise Refuse("ssh: Could not resolve hostname %s (sekimore-vm hosts end in .sekimore)" % (args[0] if args else ""))
    parts = args[0][:-len(".sekimore")].split(".")
    human = len(parts) == 2 and parts[1] == "human"
    name = parts[0]
    if len(parts) > 2 or (len(parts) == 2 and not human) or name not in st["projects"]:
        raise Refuse("ssh: %s: no such sekimore-vm host. Projects: %s." % (args[0], ", ".join(sorted(st["projects"])) or "none yet"))
    p = st["projects"][name]
    if human and not p["human_env"]:
        raise Refuse("%s: the human VM has no approved environment yet: sekimore-vm approve %s" % (name, name))
    if p["vm"] != "running":
        say("%s: stopped. Starting it for this connection ..." % name)
        start(st, name)
    if not human:
        say("agent@%s:/work$    (the agent's dev container: the AI's network rules)" % name)
        return
    if p["human"] != "running":
        fit(st, name + " (human)", HUMAN_MEMORY)
        p["human"] = "running"
        say("%s: human VM started (%dG), from the Dockerfile you approved (%s)" % (name, HUMAN_MEMORY, p["human_env"]["id"]))
    say("Human VM: your network rules. Nothing from the project folder runs by itself here",
        "(git hooks, .envrc and VS Code tasks are off): you run what you have read.",
        "human@%s:/work$" % name)


def gateway_answer(st, name, p, human, url):
    """What a request from one of the project's two VMs gets from the gateway."""
    host = re.sub(r"^https?://", "", url).split("/")[0]
    cfg = p["approved"]["config"] if p["approved"] else {}
    if host in APPS[st["app"]]["rules"]:
        say("HTTP/2 200")
        return
    if host in st["host"]["ceiling"]["deny_domains"]:
        raise Refuse("curl: (56) CONNECT tunnel failed, response 403\nsekimore-gw: %s is over this computer's ceiling" % host)
    if host in cfg.get("human", {}).get("allow_domains", []) and not human:
        raise Refuse("curl: (56) CONNECT tunnel failed, response 403\nsekimore-gw: %s is allowed from %s's human VM only" % (host, name))
    if host not in cfg.get("allow_domains", []) + cfg.get("human", {}).get("allow_domains", []):
        raise Refuse("curl: (56) CONNECT tunnel failed, response 403\nsekimore-gw: %s is not in %s's approved rules" % (host, name))
    used = [s for s, d in sorted(cfg.get("secrets", {}).items())
            if d["to"] == host and d["wire"] in ("human" if human else "agent", "both")]
    for s in used:
        if not secret_key(st, name, s):
            raise Refuse("curl: (56) CONNECT tunnel failed, response 403\n"
                         "sekimore-gw: the secret %s is not set on this computer. On the host: sekimore-vm secret set %s" % (s, s))
    say("HTTP/2 200")
    for s in used:
        say("(mock) on the way out the gateway added the secret %s; neither VM ever holds it" % s)


def mock_in(st, args):
    if len(args) < 2:
        raise Refuse("usage: mock in <project>[.human] <command ...>")
    human = args[0].endswith(".human")
    name, cmd = args[0][:-6] if human else args[0], " ".join(args[1:])
    p = project(st, name)
    if p["human" if human else "vm"] != "running":
        raise Refuse("(mock) %s is not running there: ssh %s%s.sekimore first." % (name, name, ".human" if human else ""))
    if cmd == "docker compose up -d":
        if not p["compose"]:
            raise Refuse("no configuration file provided: not found")
        p["compose_up_human" if human else "compose_up"] = True
        for service, port in p["compose"].items():
            say(" Container work-%s-1  Started" % service)
    elif cmd == "docker compose down":
        p["compose_up_human" if human else "compose_up"] = False
        say(" Network work_default  Removed")
    elif args[1] == "curl" and re.match(r"^https?://", args[-1]):
        gateway_answer(st, name, p, human, args[-1])
    elif args[1:3] == ["git", "commit"]:
        say("[release 4b1e7c2] %s" % args[-1])
        if human:
            say("sekimore: .git/hooks/pre-commit was not run: hooks are off in the human VM.",
                "          Read it, then run it yourself if you want it: sh .git/hooks/pre-commit")
    else:
        raise Refuse("(mock) played here: docker compose up -d, docker compose down, curl <url>, git commit -m <text>.")


def mock_edit(st, args):
    if len(args) < 3:
        raise Refuse("usage: mock edit <project> --allow D | --allow-url U | --schema N | --port NAME=N |\n"
                     "       --secret-to NAME=HOST | --dockerfile LINE")
    name, what, value = args[0], args[1], " ".join(args[2:])
    p = project(st, name)
    cfg = p["config"]
    if what == "--allow":
        cfg["allow_domains"].append(value)
        done = "%s: + allow_domains: %s" % (RULES_FILE, value)
    elif what == "--allow-url":
        cfg.setdefault("allow_urls", []).append(value)
        done = "%s: + allow_urls: %s" % (RULES_FILE, value)
    elif what == "--schema":
        cfg["schema"] = whole(value)
        done = "%s: schema: %s" % (RULES_FILE, value)
    elif what == "--port":
        n, port = pair(value)
        if n in RESERVED:
            raise Refuse("(mock) %s cannot be a port name: it would collide with the human VM's names." % n)
        cfg["ports"][n] = whole(port)
        done = "%s: + ports: %s: %s" % (RULES_FILE, n, port)
    elif what == "--secret-to":
        n, host = pair(value)
        cfg["secrets"].setdefault(n, {"header": "Authorization", "wire": "agent"})["to"] = host
        if host not in cfg["allow_domains"]:
            cfg["allow_domains"].append(host)
        done = "%s: secrets: %s: to: %s" % (RULES_FILE, n, host)
    elif what == "--dockerfile":
        if not p["dockerfile"] and not value.startswith("FROM "):
            raise Refuse("(mock) %s has no Dockerfile yet: its first line must be FROM <image>." % name)
        p["dockerfile"].append(value)
        done = "%s: + %s" % (ENV_FILE, value)
    else:
        raise Refuse("mock edit: unknown %s" % what)
    p["changed_files"] = min(2, p["changed_files"] + 1) if what == "--dockerfile" else max(1, p["changed_files"])
    say("(mock) %s, in the repo: %s" % (name, done))


def mock_show(st, args):
    if len(args) != 1:
        raise Refuse("usage: mock show <project>")
    p = project(st, args[0])
    cfg = p["config"]
    say("# %s" % RULES_FILE, "schema: %d" % cfg["schema"])
    if cfg.get("base_images"):
        say("base_images:", *["  - %s" % i for i in cfg["base_images"]])
    say("allow_domains:")
    say(*["  - %s" % d for d in cfg["allow_domains"]])
    if cfg.get("allow_urls"):
        say("allow_urls:", *["  - %s" % u for u in cfg["allow_urls"]])
    if cfg.get("human"):
        say("human:", "  allow_domains:", *["    - %s" % d for d in cfg["human"]["allow_domains"]])
    if cfg.get("secrets"):
        say("secrets:")
        for n, s in sorted(cfg["secrets"].items()):
            say("  %s:" % n, "    to: %s" % s["to"], "    header: %s" % s["header"], "    wire: %s" % s["wire"])
    if cfg.get("ports"):
        say("ports:", *["  %s: %d" % kv for kv in sorted(cfg["ports"].items())])
    say("# %s" % ENV_FILE, *(p["dockerfile"] or ["# (none: the app's default environment)"]))
    say("# compose.yaml (services: published port)", *["#   %s: %s" % (s, port or "-") for s, port in p["compose"].items()])


def mock_release(st, args):
    if len(args) != 1 or args[0] not in APPS:
        raise Refuse("mock release: the mock knows versions %s" % ", ".join(APPS))
    if args[0] not in st["released"]:
        st["released"].append(args[0])
    say("(mock) sekimore-vm %s is published (reads project config %s)" % (args[0], reads(st, args[0])))
    if idle(st):
        update_itself(st)


def mock_folder_gone(st, args):
    if len(args) != 1 or "folder" not in st["host"]["projects"].get(args[0], {}):
        raise Refuse("mock folder-gone: first sync a folder: sekimore-vm set <project>.folder <path>")
    st["projects"][args[0]]["folder_gone"] = True
    say("(mock) %s: the host folder %s is gone" % (args[0], st["host"]["projects"][args[0]]["folder"]))


def mock_agent_work(st, args):
    if len(args) != 1:
        raise Refuse("usage: mock agent-work <project>")
    p = project(st, args[0])
    p["changed_files"] = max(1, p["changed_files"])
    say("(mock) %s: the agent built the site into public/ on branch release. About 2 s later the human VM has it too." % args[0])


def mock_mass_delete(st, args):
    if len(args) != 1:
        raise Refuse("usage: mock mass-delete <project>")
    project(st, args[0])["paused"] = {"count": 412, "where": "src/"}
    say("(mock) %s: the agent ran `rm -rf src/` (412 files)" % args[0])


def mock_break(st, args):
    if len(args) != 1 or args[0] not in APPS:
        raise Refuse("mock break: the mock knows versions %s" % ", ".join(APPS))
    st["broken"].append(args[0])
    say("(mock) the gateway of %s will fail to start" % args[0])


MOCK = {"ssh": mock_ssh, "in": mock_in, "edit": mock_edit, "show": mock_show, "release": mock_release,
        "folder-gone": mock_folder_gone, "agent-work": mock_agent_work, "mass-delete": mock_mass_delete,
        "break": mock_break}


def cmd_mock(st, args):
    if not args or args[0] not in MOCK:
        raise Refuse("mock: one of %s" % ", ".join(MOCK))
    MOCK[args[0]](st, args[1:])


COMMANDS = {"setup": cmd_setup, "doctor": cmd_doctor, "version": cmd_version, "status": cmd_status, "add": cmd_add, "approve": cmd_approve,
            "start": cmd_start, "stop": cmd_stop, "restart": cmd_restart, "rename": cmd_rename,
            "remove": cmd_remove, "secret": cmd_secret, "set": cmd_set, "where": cmd_where,
            "port": cmd_port, "open": cmd_open, "code": cmd_code, "update": cmd_update, "mock": cmd_mock}

HELP = """sekimore-vm (mock)
  setup / doctor                  first run (once) / check this computer
  status                          every project: VMs, rules, environment, what to do next
  add <git-url | folder | new-name> [--name N] [--branch B]
  approve <project> [--restore]   see and approve what the project asks for
  start | stop | restart <project>      (stop --all)
  ssh <project>.sekimore          the agent's dev container; <project>.human.sekimore: the human VM
                                  (in the mock: mock ssh <host>)
  code <project> [--human]        VS Code over Remote-SSH
  port ls <project> / open <project> [name] [--human]
  secret set | rm <name> [--project P] / secret ls
  set <scope>.<key> <value>       the host config
  where <project> [key]           each value and the file it comes from
  rename <project> <new-name> / remove <project> | --all
  update [--to VERSION | --rollback]    now; left alone, the app updates itself (set updates.auto off)
  version
mock only: demo, reset, mock ... (see the top of this file)"""


def run(args):
    """One command against the state in home(). Returns the exit code."""
    if not args or args[0] in ("help", "-h", "--help"):
        say(HELP)
        return 0
    if args[0] == "reset":
        shutil.rmtree(home(), ignore_errors=True)
        say("(mock) state forgotten: %s" % home())
        return 0
    if args[0] == "demo":
        return demo()
    if args[0] not in COMMANDS:
        say("sekimore-vm: unknown command %s. Try: sekimore-vm help" % args[0])
        return 2
    st = load()
    try:
        COMMANDS[args[0]](st, list(args[1:]))
    except Refuse as e:
        say(str(e))
        save(st)
        return 1
    save(st)
    return 0


# ---- the journeys ------------------------------------------------------------------------
# Each step is (what the person types, what they answer). README.md shows the same steps with
# their output; test_mock.py checks that the two agree.

GIT = "git@git.example.com:team/"
JOURNEYS = [
    ("1. Install", [
        ("$ sekimore-vm setup", ""),
    ]),
    ("2. New project: a teammate's repo, a repo without our files, an empty one", [
        ("$ sekimore-vm add %sshop.git" % GIT, "y|value-1"),
        ("$ sekimore-vm add %stool.git" % GIT, "y"),
        ("$ sekimore-vm add notes", "y"),
    ]),
    ("3. Get in: ssh and VS Code", [
        ("$ ssh shop.sekimore", ""),
        ("$ sekimore-vm code shop", ""),
        ("$ sekimore-vm stop shop", ""),
        ("$ ssh shop.sekimore", ""),
    ]),
    ("4. Several projects at once", [
        ("$ sekimore-vm add %sblog.git" % GIT, "y|"),
        ("$ sekimore-vm stop tool notes", ""),
        ("$ sekimore-vm start blog", ""),
        ("$ sekimore-vm add %sshop.git" % GIT, ""),
        ("$ sekimore-vm add %sshop.git --name shop-fix --branch fix" % GIT, "y"),
        ("$ sekimore-vm status", ""),
        ("$ sekimore-vm secret set deploy_token", "value-2"),
    ]),
    ("5. Change a rule", [
        ("$ sekimore-vm mock edit shop --allow api.example.com", ""),
        ("$ sekimore-vm status", ""),
        ("$ sekimore-vm approve shop", "y"),
        ("$ sekimore-vm where shop", ""),
        ("$ sekimore-vm set ceiling.deny_domains gist.github.com", ""),
        ("$ sekimore-vm mock edit blog --allow gist.github.com", ""),
        ("$ sekimore-vm approve blog", "y"),
    ]),
    ("6. The environment: Dockerfile and compose", [
        ("$ sekimore-vm mock edit shop --dockerfile RUN apt-get install -y ripgrep", ""),
        ("$ sekimore-vm status", ""),
        ("$ sekimore-vm restart shop", ""),
        ("$ sekimore-vm approve shop", "y"),
        ("agent@shop:/work$ docker compose up -d", ""),
        ("$ sekimore-vm port ls shop", ""),
        ("$ sekimore-vm open shop web", ""),
    ]),
    ("7. Two VMs per project: the agent prepares, you finish", [
        ("$ sekimore-vm mock agent-work blog", ""),
        ("agent@blog:/work$ curl -sI https://deploy.example.com/", ""),
        ("$ ssh blog.human.sekimore", ""),
        ("human@blog:/work$ git commit -m release", ""),
        ("human@blog:/work$ curl -sI https://deploy.example.com/", ""),
        ("human@blog:/work$ docker compose up -d", ""),
        ("$ sekimore-vm port ls blog", ""),
        ("$ sekimore-vm mock mass-delete blog", ""),
        ("$ sekimore-vm approve blog", "n"),
        ("$ sekimore-vm approve blog --restore", ""),
    ]),
    ("8. Secrets: see, rotate, separate", [
        ("$ sekimore-vm secret ls", ""),
        ("$ sekimore-vm secret set npm_token", "value-3"),
        ("$ sekimore-vm secret set npm_token --project blog", "value-4"),
        ("$ sekimore-vm where blog secrets", ""),
    ]),
    ("9. A project config written for a newer app", [
        ("$ sekimore-vm mock edit shop-fix --allow-url https://api.example.com/v1/", ""),
        ("$ sekimore-vm mock edit shop-fix --schema 2", ""),
        ("$ sekimore-vm mock release 0.5.0", ""),
        ("$ sekimore-vm status", ""),
        ("$ sekimore-vm approve shop-fix", ""),
    ]),
    ("10. The app updates itself", [
        ("$ sekimore-vm restart shop-fix", ""),
        ("$ sekimore-vm status", ""),
        ("$ sekimore-vm approve shop-fix", "y"),
        ("$ sekimore-vm update", "y"),
    ]),
    ("11. Teammates on older and newer apps, same repo", [
        ("$ sekimore-vm mock edit shop --allow-url https://api.example.com/v2/", ""),
        ("$ sekimore-vm approve shop", "y"),
    ]),
    ("12. Remove a project, stop everything, rename", [
        ("$ sekimore-vm remove blog", "blog"),
        ("$ sekimore-vm secret ls", ""),
        ("$ sekimore-vm stop --all", ""),
        ("$ sekimore-vm rename shop-fix shop2", ""),
    ]),
    ("13. An update that breaks, and going back", [
        ("$ sekimore-vm start shop", ""),
        ("$ sekimore-vm mock release 0.5.1", ""),
        ("$ sekimore-vm mock break 0.5.1", ""),
        ("$ sekimore-vm update", "y"),
        ("$ sekimore-vm update --rollback", ""),
        ("$ sekimore-vm update --to 0.4.0", "y"),
        ("$ sekimore-vm start shop", ""),
        ("$ sekimore-vm update", ""),
    ]),
]


def to_args(typed):
    """What the person types in the doc -> the arguments this mock takes."""
    m = re.match(r"^(agent|human)@([a-z0-9-]+):/work\$ (.*)$", typed)
    if m:
        return ["mock", "in", m.group(2) + (".human" if m.group(1) == "human" else "")] + m.group(3).split()
    words = typed[2:].split()
    if words[0] == "ssh":
        return ["mock"] + words
    if words[0] != "sekimore-vm":
        raise ValueError(typed)
    return words[1:]


def demo():
    """Play every journey on a fresh state kept apart from the one typed commands use."""
    os.environ["SEKIMORE_VM_MOCK_HOME"] = os.path.join(home(), "demo")
    shutil.rmtree(home(), ignore_errors=True)
    stdin = sys.stdin
    try:
        for title, steps in JOURNEYS:
            say("", "## " + title, "")
            for typed, answer in steps:
                say(typed)
                sys.stdin = io.StringIO(answer.replace("|", "\n") + "\n")
                run(to_args(typed))
    finally:
        sys.stdin = stdin
    return 0


if __name__ == "__main__":
    sys.exit(run(sys.argv[1:]))
