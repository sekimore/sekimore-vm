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
    used = set()

    def block(m):
        j, first, last = (int(x) for x in m.groups())
        steps = [(j, i) for i in range(first, last + 1)]
        used.update(steps)
        return "```console\n%s\n```" % "\n".join(out[s] for s in steps)

    with open(os.path.join(HERE, "README.in.md"), encoding="utf-8") as f:
        text = re.sub(r"<<(\d+):(\d+)-(\d+)>>", block, f.read())
    missing = sorted(set(out) - used)
    if missing:
        raise SystemExit("README.in.md does not show these (journey, step): %s" % missing)
    return text


if __name__ == "__main__":
    with open(os.path.join(HERE, "README.md"), "w", encoding="utf-8") as f:
        f.write(render())
