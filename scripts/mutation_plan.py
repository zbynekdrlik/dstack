# SPDX-License-Identifier: MIT OR Apache-2.0
"""The mutation gate's plan (dstack #568): how many shards, and which tests
each mutant runs.

Reads cargo-mutants' `--list --json` (the diff's mutants) and
`cargo metadata --no-deps --format-version 1` (the workspace) and prints
`key=value` lines for `$GITHUB_OUTPUT`:

- `count`: the mutants listed.
- `shards`: a JSON list `[0, 1, ...]`, one shard per `PER_SHARD` mutants
  (`[0]` when there are none, so the gate still reports).
- `args`: cargo-mutants options for every run of this plan:
  `--test-package` for each mutated package and each workspace package that
  depends on one (normal, dev or build, transitively: only a crate that
  links the mutated one has a test that can catch its mutant), then
  `--cargo-arg`s naming the targets that run per mutant: `--lib`, and each
  of `PER_MUTANT_TESTS` that one of those packages has. `--cargo-arg`
  reaches cargo-mutants' build phase too, so a mutant builds only what it
  runs (its `additional_cargo_test_args` reach the test phase only, and the
  build linked every integration test of the workspace per mutant).

`--packages A B ...` instead of `--mutants` plans for every mutant of those
packages (the full sweep: `args` only matter there).

A `--test` naming a target none of the selected packages has fails cargo,
and cargo-mutants then counts every mutant CAUGHT (dstack #325): the names
are only given for a package that has them, and a name no workspace
package has at all fails the plan.

Local use (the gate's own args):
`cargo mutants --in-diff d $(python3 scripts/mutation_plan.py --metadata m --mutants l --args)`
"""
import argparse
import json
import math
import sys

# Mutants a shard runs: two at once (`--jobs 2`), so 7 a slot. At the
# measured ~93 s a mutant a slot before #568 (PR #566's run 48109081592,
# every test target built per mutant) that is about 13.5 minutes with the
# setup and the first cold build; every mutant a 60 s timeout, about 16.
PER_SHARD = 14
# GitHub's limit on a matrix's jobs.
MAX_SHARDS = 256
# Integration tests that run per mutant beside the unit tests: fast, no
# Dante ports (the whole-device tests run in the test job only).
PER_MUTANT_TESTS = ("hot_path", "resample_timing")


class PlanError(Exception):
    pass


def workspace(metadata):
    """{package name: (set of workspace packages it depends on, set of its
    test target names)} for the workspace's members."""
    members = set(metadata["workspace_members"])
    packages = [p for p in metadata["packages"] if p["id"] in members]
    names = {p["name"] for p in packages}
    out = {}
    for p in packages:
        deps = {
            d["name"]
            for d in p["dependencies"]
            if d["name"] in names and d.get("path")
        }
        tests = {t["name"] for t in p["targets"] if "test" in t["kind"]}
        out[p["name"]] = (deps, tests)
    return out


def dependents(ws, mutated):
    """The mutated packages and every workspace package that depends on one
    of them, directly or through another."""
    unknown = sorted(set(mutated) - set(ws))
    if unknown:
        raise PlanError("not workspace packages: %s" % ", ".join(unknown))
    found = set(mutated)
    grew = True
    while grew:
        grew = False
        for name, (deps, _) in ws.items():
            if name not in found and deps & found:
                found.add(name)
                grew = True
    return found


def cargo_targets(ws, test_packages):
    """`--lib` and each per-mutant integration test one of the test
    packages has."""
    every = set().union(*(tests for _, tests in ws.values()))
    gone = [t for t in PER_MUTANT_TESTS if t not in every]
    if gone:
        raise PlanError(
            "no workspace package has the test target(s) %s: update "
            "PER_MUTANT_TESTS" % ", ".join(gone))
    targets = ["--lib"]
    for t in PER_MUTANT_TESTS:
        if any(t in ws[p][1] for p in test_packages):
            targets += ["--test", t]
    return targets


def args_for(ws, mutated):
    test_packages = sorted(dependents(ws, mutated))
    args = ["--test-package=%s" % p for p in test_packages]
    args += ["--cargo-arg=%s" % a for a in cargo_targets(ws, test_packages)]
    return args


def shard_count(count, per_shard=PER_SHARD):
    shards = max(1, math.ceil(count / per_shard))
    if shards > MAX_SHARDS:
        raise PlanError(
            "%d mutants need %d shards of %d, more than GitHub's %d jobs: "
            "split the PR" % (count, shards, per_shard, MAX_SHARDS))
    return shards


def plan(metadata, mutants=None, packages=None, per_shard=PER_SHARD):
    """{"count", "shards", "args"} for a mutant list or a package list."""
    ws = workspace(metadata)
    if mutants is not None:
        mutated = sorted({m["package"] for m in mutants})
        count = len(mutants)
    else:
        mutated = sorted(set(packages))
        count = None
    out = {"args": " ".join(args_for(ws, mutated)) if mutated else ""}
    if count is not None:
        out["count"] = count
        out["shards"] = json.dumps(list(range(shard_count(count, per_shard))))
    return out


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--metadata", required=True,
                    help="cargo metadata --no-deps --format-version 1 output")
    src = ap.add_mutually_exclusive_group(required=True)
    src.add_argument("--mutants", help="cargo mutants --list --json output")
    src.add_argument("--packages", nargs="+", help="plan for all of these packages")
    ap.add_argument("--per-shard", type=int, default=PER_SHARD)
    ap.add_argument("--args", action="store_true",
                    help="print only the cargo-mutants args")
    a = ap.parse_args(argv)
    if a.per_shard < 1:
        ap.error("--per-shard must be at least 1")
    with open(a.metadata) as f:
        metadata = json.load(f)
    mutants = None
    if a.mutants:
        with open(a.mutants) as f:
            text = f.read()
        # cargo-mutants 27.1 prints nothing at all (exit 0, "No mutants to
        # filter" on stderr) for a diff whose every file is excluded.
        mutants = json.loads(text) if text.strip() else []
    try:
        out = plan(metadata, mutants=mutants, packages=a.packages,
                   per_shard=a.per_shard)
    except PlanError as e:
        print("mutation plan: %s" % e, file=sys.stderr)
        return 1
    if a.args:
        print(out["args"])
    else:
        for key in ("count", "shards", "args"):
            if key in out:
                print("%s=%s" % (key, out[key]))
    return 0


if __name__ == "__main__":
    sys.exit(main())
