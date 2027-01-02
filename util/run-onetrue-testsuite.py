#!/usr/bin/env python3
# This file is part of the uutils awk package.
#
# For the full copyright and license information, please view the LICENSE
# file that was distributed with this source code.

"""Run the onetrue-awk testsuite against the Rust awk implementation."""

import argparse
import json
import os
import re
import resource
import shutil
import signal
import subprocess
import sys
import tempfile
import time
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime, timezone
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
IGNORE_FILE = REPO / "util" / "onetrue-ignore.txt"
TIMEOUT = 60
MAX_MEMORY = 4 << 30
NOT_RUN = {
    "T.arnold": "same tests as bugs-fixed",
    "T.beebe": "tests from gawk's own testsuite",
    "T.errmsg": "wording of onetrue-awk's messages",
    "T.utf8bad": "onetrue-awk's handling of invalid UTF-8",
}
# What the T.* scripts print for a failed check, and what a broken awk prints.
FAILURE_RE = re.compile(rb"(?i)\bbad\b|\bfail(s|ed)\b|\bfatal\b|\bpanicked\b|\berror:")


def run(cmd, cwd, env, merge_stderr=False):
    """Return (succeeded, output), or (None, b"") on a timeout."""
    proc = subprocess.Popen(
        cmd,
        cwd=cwd,
        env=env,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT if merge_stderr else subprocess.DEVNULL,
        start_new_session=True,
    )
    try:
        output, _ = proc.communicate(timeout=TIMEOUT)
    except subprocess.TimeoutExpired:
        # The awk that a T.* script started holds the pipe open too.
        os.killpg(proc.pid, signal.SIGKILL)
        proc.communicate()
        return None, b""
    return proc.returncode == 0, output


def run_test(suite, name, awk):
    """Run one test with `awk` in its own copy of the upstream layout."""
    with tempfile.TemporaryDirectory() as tmp:
        tmp = Path(tmp)
        source = suite / ("bugs-fixed" if name.endswith(".awk") else "testdir")
        cwd = tmp / source.name
        shutil.copytree(source, cwd)
        (tmp / "a.out").symlink_to(awk)
        env = {k: v for k, v in os.environ.items() if k != "UUTILS_DIAG"}
        env.update(
            LC_ALL="C.UTF-8",
            TMPDIR=str(tmp),
            PATH=f".:{env['PATH']}",
            awk="../a.out",
            oldawk="../a.out",
        )
        if name.startswith("T."):
            shutil.copy(suite / "echo", cwd / "echo")
            return run(["sh", f"./{name}"], cwd, env, merge_stderr=True)
        if name.endswith(".awk"):
            data = Path(name).with_suffix(".in").name
            args = [data] if (cwd / data).exists() else []
            return run(["../a.out", "-f", name, *args], cwd, env, merge_stderr=True)
        data = ["test.countries"] * 2 if name.startswith("p.") else ["test.data"]
        return run(["../a.out", "-f", name, *data], cwd, env)


def failures(suite, name, awk, reference):
    """Return what went wrong in a test, one message per failed check."""
    succeeded, output = run_test(suite, name, awk)
    if succeeded is None:
        return ["timeout"]

    if name.endswith(".awk"):
        expected = [
            path.read_bytes()
            for suffix in (".ok", ".ok2")
            if (path := (suite / "bugs-fixed" / name).with_suffix(suffix)).exists()
        ]
        return [] if output in expected else ["output differs"]

    ref_succeeded, ref_output = run_test(suite, name, reference)
    if (succeeded, output) == (ref_succeeded, ref_output):
        return []
    if name.startswith("T."):
        known = set(ref_output.splitlines())
        # Panic messages hold a thread id. gawk rejects the same ranges.
        lines = re.sub(rb"(thread '.*') \(\d+\)", rb"\1", output).splitlines()
        checks = [
            line.decode(errors="backslashreplace").strip()
            for line in lines
            if FAILURE_RE.search(line)
            and line not in known
            and b"invalid range endpoint" not in line
        ]
        if known - set(lines):
            checks.append("output is incomplete")
        if succeeded != ref_succeeded:
            checks.append("exit status differs")
        return list(dict.fromkeys(checks))
    return ["output differs" if output != ref_output else "exit status differs"]


def load_ignored():
    """Return {test: set of ignored messages}; an empty set is the whole test."""
    ignored = {}
    for line in IGNORE_FILE.read_text().splitlines():
        if line and not line.startswith("#"):
            name, _, message = line.partition("\t")
            ignored.setdefault(name, set()).update([message] if message else [])
    return ignored


def discover(suite):
    names = [
        path.name
        for pattern in ("T.*", "p.*", "t.*")
        for path in (suite / "testdir").glob(pattern)
    ]
    names += [
        path.name
        for path in (suite / "bugs-fixed").glob("*.awk")
        if path.with_suffix(".ok").exists()
    ]
    return sorted(names)


def build(suite):
    """Build the reference awk and the helper that the T.* scripts call."""
    subprocess.run(["make", "-C", suite], check=True, stdout=subprocess.DEVNULL)
    subprocess.run(
        ["cc", "-w", "-o", suite / "echo", suite / "testdir" / "echo.c"], check=True
    )
    return suite / "a.out"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("tests", nargs="*", metavar="TEST", help="default: all of them")
    parser.add_argument("-q", "--quiet", action="store_true", help="only show failures")
    parser.add_argument("--json-output", type=Path, metavar="FILE")
    parser.add_argument("--awk", type=Path, help="test this awk, not the Rust one")
    parser.add_argument(
        "--print-ignore",
        action="store_true",
        help=f"print the failures in the format of {IGNORE_FILE.name}",
    )
    args = parser.parse_args()

    suite = Path(os.environ.get("ONETRUE_AWK_DIR", REPO.parent / "onetrue-awk"))
    suite = suite.resolve()
    if not (suite / "testdir").is_dir():
        sys.exit(
            f"onetrue-awk not found at {suite}; get it with:\n"
            f"  git clone https://github.com/onetrueawk/awk {suite}"
        )
    reference = build(suite)
    if args.awk:
        awk = args.awk.resolve()
    else:
        subprocess.run(["cargo", "build", "--release"], cwd=REPO, check=True)
        awk = REPO / "target" / "release" / "awk"

    names = discover(suite)
    if unknown := set(args.tests) - set(names):
        sys.exit(f"unknown tests: {' '.join(sorted(unknown))}")
    names = args.tests or names
    ignored = {} if args.print_ignore else load_ignored()

    def classify(name):
        if name in NOT_RUN:
            return name, "SKIP", [NOT_RUN[name]]
        if ignored.get(name) == set():
            return name, "SKIP", ["mawk and gawk differ from onetrue-awk"]
        found = failures(suite, name, awk, reference)
        left = [msg for msg in found if msg not in ignored.get(name, ())]
        return name, "FAIL" if left else "PASS", left

    # Inherited by the tests, some of which crash or allocate without bounds.
    resource.setrlimit(resource.RLIMIT_CORE, (0, 0))
    resource.setrlimit(resource.RLIMIT_AS, (MAX_MEMORY, MAX_MEMORY))
    start = time.monotonic()
    with ThreadPoolExecutor(os.cpu_count()) as pool:
        results = list(pool.map(classify, names))
    duration = round(time.monotonic() - start)

    if args.print_ignore:
        for name, status, messages in results:
            for message in messages if status == "FAIL" else []:
                print(f"{name}\t{message}" if name.startswith("T.") else name)
        return 0

    for name, status, messages in results:
        if status == "FAIL" or not args.quiet:
            print(f"[{status}] {name}")
        if status == "FAIL":
            for message in messages:
                print(f"  | {message}")

    statuses = [status for _, status, _ in results]
    summary = {
        "total": len(results),
        "passed": statuses.count("PASS"),
        "failed": statuses.count("FAIL"),
        "skipped": statuses.count("SKIP"),
        "duration_seconds": duration,
    }
    print(
        f"onetrue-awk tests summary = TOTAL: {summary['total']}"
        f" / PASS: {summary['passed']} / FAIL: {summary['failed']}"
        f" / SKIP: {summary['skipped']}"
    )
    if args.json_output:
        report = {
            "timestamp": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
            "summary": summary,
            "tests": [
                {"name": name, "status": status, "error": "\n".join(messages)}
                for name, status, messages in results
            ],
        }
        args.json_output.write_text(json.dumps(report, indent=2) + "\n")
    return 1 if summary["failed"] else 0


if __name__ == "__main__":
    sys.exit(main())
