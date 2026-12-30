#!/usr/bin/env python3
"""Workflow guard.

Fails when:
  * any workflow uses the `pull_request_target` trigger, or
  * a workflow with a job on a self-hosted runner (runs-on contains
    `self-hosted` or a home label) can be triggered by anything other than
    `workflow_dispatch`, or
  * a job that uses the `release` environment (the signing secrets) runs on
    anything but literal GitHub-hosted labels (macos-*, ubuntu-*, windows-*),
    whatever triggers it, or names its environment with an expression, or
  * a job calls a reusable workflow other than a local ./.github/workflows/ one.

Labels and environment names are compared case-insensitively, as GitHub does.

The home runners are the maintainer's own machines: manual dispatch only.

Usage: workflow_guard.py [FILE_OR_DIR ...]   (default: .github/workflows)
Needs PyYAML (preinstalled on ubuntu-latest runners).
"""
import re
import sys
from pathlib import Path

import yaml

HOME_LABELS = {"self-hosted", "vm-mac-arm64", "vm-win-x64", "windows-build"}
ALLOWED_EVENTS = {"workflow_dispatch"}
SECRET_ENVIRONMENTS = {"release"}
EXPR = re.compile(r"\$\{\{(.*?)\}\}", re.S)
HOSTED_LABEL = re.compile(r"(macos|ubuntu|windows)-[a-z0-9.-]+")
LOCAL_REUSABLE = "./.github/workflows/"


def events(doc):
    # YAML 1.1 parses the bare key `on` as boolean True.
    if "on" in doc:
        on = doc["on"]
    elif True in doc:
        on = doc[True]
    else:
        return None
    if isinstance(on, str):
        return [on]
    if isinstance(on, list):
        return [str(e) for e in on]
    if isinstance(on, dict):
        return [str(e) for e in on]
    return []


def strings(node):
    if isinstance(node, str):
        yield node
    elif isinstance(node, dict):
        for k, v in node.items():
            yield from strings(k)
            yield from strings(v)
    elif isinstance(node, list):
        for v in node:
            yield from strings(v)


def self_hosted_reason(job):
    """Return a reason string if the job may run on a home runner, else None."""
    runs_on = job.get("runs-on")
    if runs_on is None:
        return None
    if isinstance(runs_on, dict) and "group" in runs_on:
        return "uses a runner group"
    values = list(strings(runs_on))
    for v in values:
        if EXPR.search(v):
            # Only `matrix.*` expressions can be resolved; anything else
            # (inputs, vars, ...) is treated as possibly self-hosted.
            if any(not e.strip().startswith("matrix.") for e in EXPR.findall(v)):
                return "runs-on uses an expression that cannot be resolved"
            matrix = (job.get("strategy") or {}).get("matrix")
            values += list(strings(matrix))
    hit = sorted({v.strip() for v in values if v.strip().lower() in HOME_LABELS})
    return "runs-on has " + ", ".join(hit) if hit else None


def hosted_only_reason(job):
    """Return a reason string unless runs-on is only literal GitHub-hosted labels."""
    runs_on = job.get("runs-on")
    if isinstance(runs_on, str):
        labels = [runs_on]
    elif isinstance(runs_on, list) and runs_on and all(isinstance(v, str) for v in runs_on):
        labels = runs_on
    else:
        return "runs-on is not a literal label or list of labels"
    bad = [
        v
        for v in labels
        if v.strip().lower() in HOME_LABELS or not HOSTED_LABEL.fullmatch(v.strip().lower())
    ]
    return "runs-on has " + ", ".join(bad) if bad else None


def environment_name(job):
    env = job.get("environment")
    if isinstance(env, dict):
        env = env.get("name")
    return env if isinstance(env, str) else None


def check(path):
    errors = []
    try:
        doc = yaml.safe_load(Path(path).read_text(encoding="utf-8"))
    except yaml.YAMLError as e:
        return [f"{path}: invalid YAML: {e}"]
    if not isinstance(doc, dict):
        return [f"{path}: not a workflow mapping"]
    evs = events(doc)
    if evs is None:
        return [f"{path}: no `on:` trigger found"]
    if "pull_request_target" in evs:
        errors.append(f"{path}: pull_request_target is not allowed")
    jobs = doc.get("jobs") or {}
    for name, job in jobs.items():
        if not isinstance(job, dict):
            continue
        uses = job.get("uses")
        if uses is not None and not (isinstance(uses, str) and uses.startswith(LOCAL_REUSABLE)):
            errors.append(
                f"{path}: job `{name}` calls the reusable workflow {uses!r}; "
                f"only local ones ({LOCAL_REUSABLE}...) are allowed"
            )
        reason = self_hosted_reason(job)
        env = environment_name(job)
        if env is not None and EXPR.search(env):
            errors.append(
                f"{path}: job `{name}` sets its environment with an expression; "
                "name it literally"
            )
        elif env is not None and env.strip().lower() in SECRET_ENVIRONMENTS:
            hosted = hosted_only_reason(job)
            if hosted:
                errors.append(
                    f"{path}: job `{name}` ({hosted}) uses the `{env}` environment; "
                    "it must run on GitHub-hosted labels only (macos-*, ubuntu-*, windows-*)"
                )
        if reason:
            extra = sorted(set(evs) - ALLOWED_EVENTS - {"pull_request_target"})
            if extra:
                errors.append(
                    f"{path}: job `{name}` ({reason}) is on a self-hosted runner "
                    f"but the workflow also triggers on: {', '.join(extra)}; "
                    "only workflow_dispatch is allowed"
                )
    return errors


def main(argv):
    targets = argv or [".github/workflows"]
    files = []
    for t in targets:
        p = Path(t)
        if p.is_dir():
            files += sorted(list(p.glob("*.yml")) + list(p.glob("*.yaml")))
        else:
            files.append(p)
    if not files:
        print("workflow guard: no workflow files found", file=sys.stderr)
        return 1
    errors = [e for f in files for e in check(f)]
    for e in errors:
        print(f"ERROR: {e}", file=sys.stderr)
    if not errors:
        print(f"workflow guard: {len(files)} workflow(s) ok")
    return 1 if errors else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
