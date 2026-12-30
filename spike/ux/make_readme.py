#!/usr/bin/env python3
"""Writes README.md from README.in.md: each <<journey:first-last>> mark becomes a console block
with what svm_mock.py prints for those steps of that journey. Run it after changing either file;
test_mock.py fails when README.md is stale."""
import contextlib
import io
import os
import re
import sys
import tempfile

# (typed, lines printed) per journey before the one-zone-VM change (2026-12-22), to mark what grew.
# Journeys added later have no entry and show as new.
BEFORE = {1: (2, 11), 2: (3, 22), 3: (4, 4), 4: (8, 53), 5: (5, 31), 6: (6, 18), 7: (10, 22), 8: (4, 9), 9: (2, 8),
          10: (4, 14), 11: (1, 7), 12: (4, 6), 13: (7, 17), 14: (5, 6), 15: (9, 18), 16: (2, 17), 17: (4, 6)}
HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import svm_mock  # noqa: E402


def render():
    out = {}
    with tempfile.TemporaryDirectory() as tmp:
        os.environ["SEKIMORE_VM_MOCK_HOME"] = tmp
        stdin = sys.stdin
        try:
            for j, (_, steps) in enumerate(svm_mock.JOURNEYS, 1):
                for i, (typed, answer) in enumerate(steps, 1):
                    buf = io.StringIO()
                    sys.stdin = io.StringIO(answer.replace("|", "\n") + "\n")
                    with contextlib.redirect_stdout(buf):
                        svm_mock.run(svm_mock.to_args(typed))
                    out[(j, i)] = "\n".join([typed] + [line.rstrip() for line in buf.getvalue().splitlines()])
        finally:
            sys.stdin = stdin
    counts = {}
    for (j, i), text in out.items():
        typed, printed = counts.get(j, (0, 0))
        counts[j] = (typed + (not text.startswith("$ mock ")), printed + len(text.splitlines()) - 1)
    rows = ["| Journey | Typed | Lines | Before | |", "|---|---|---|---|---|"]
    for j, (title, _) in enumerate(svm_mock.JOURNEYS, 1):
        typed, printed = counts[j]
        was = BEFORE.get(j)
        longer = was and (typed > was[0] or printed > was[1])
        rows.append("| %s | %d | %d | %s | %s |" % (title.split(":")[0], typed, printed,
                                                    "%d / %d" % was if was else "new", "longer" if longer else ""))
    used = set()

    def block(m):
        j, first, last = (int(x) for x in m.groups())
        steps = [(j, i) for i in range(first, last + 1)]
        used.update(steps)
        return "```console\n%s\n```" % "\n".join(out[s] for s in steps)

    with open(os.path.join(HERE, "README.in.md"), encoding="utf-8") as f:
        text = re.sub(r"<<(\d+):(\d+)-(\d+)>>", block, f.read()).replace("<<counts>>", "\n".join(rows))
    missing = sorted(set(out) - used)
    if missing:
        raise SystemExit("README.in.md does not show these (journey, step): %s" % missing)
    return text


if __name__ == "__main__":
    with open(os.path.join(HERE, "README.md"), "w", encoding="utf-8") as f:
        f.write(render())
