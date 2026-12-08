# SPDX-License-Identifier: MIT OR Apache-2.0
"""Tests of the mutation gate's plan (dstack #568)."""
import io
import json
import os
import sys
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import mutation_plan as mp  # noqa: E402


def package(name, deps=(), tests=(), dev=(), outside=()):
    """A workspace member as `cargo metadata --no-deps` gives it."""
    dependencies = [{"name": d, "kind": None, "path": "/w/crates/" + d} for d in deps]
    dependencies += [{"name": d, "kind": "dev", "path": "/w/crates/" + d} for d in dev]
    # A registry dependency: no path.
    dependencies += [{"name": d, "kind": None} for d in outside]
    targets = [{"name": name.replace("-", "_"), "kind": ["lib"]}]
    targets += [{"name": t, "kind": ["test"]} for t in tests]
    return {"id": "path+file:///w/crates/%s#0.1.0" % name, "name": name,
            "dependencies": dependencies, "targets": targets}


# The shape of dstack's workspace (cargo metadata of 0.6.271).
PACKAGES = [
    package("dstack-audio-io"),
    package("dstack-resample", tests=["resample_timing", "resample_quality"]),
    package("dstack", deps=["dstack-audio-io"], tests=["hot_path", "system_clock"],
            outside=["tokio"]),
    package("dlink", deps=["dstack", "dstack-audio-io", "dstack-resample"], tests=["link"]),
    package("dstack-asio", deps=["dlink", "dstack", "dstack-audio-io", "dstack-resample"]),
    package("dtray", deps=["dlink", "dstack", "dstack-asio", "dstack-resample"],
            tests=["dtray_cli"]),
    package("dstack-endpoint", deps=["dlink", "dstack"]),
    package("dlisten", deps=["dlink", "dstack", "dstack-endpoint", "dtray"]),
    package("dstack-far", deps=["dlink", "dstack"], tests=["whole_path"]),
    package("dsend", deps=["dlink", "dstack", "dstack-endpoint", "dstack-far"]),
]


def metadata(packages=PACKAGES):
    return {"packages": packages, "workspace_members": [p["id"] for p in packages]}


def mutants(*pkgs):
    return [{"package": p, "name": "%s mutant %d" % (p, i)} for i, p in enumerate(pkgs)]


ALL_BUT_LEAVES = ["dlink", "dlisten", "dsend", "dstack", "dstack-asio",
                  "dstack-endpoint", "dstack-far", "dtray"]


class Dependents(unittest.TestCase):
    def setUp(self):
        self.ws = mp.workspace(metadata())

    def test_a_dstack_mutant_is_judged_by_every_crate_that_links_dstack(self):
        self.assertEqual(sorted(mp.dependents(self.ws, ["dstack"])), ALL_BUT_LEAVES)

    def test_a_leaf_crate_is_judged_by_itself_and_its_dependents_only(self):
        self.assertEqual(sorted(mp.dependents(self.ws, ["dtray"])), ["dlisten", "dtray"])
        self.assertEqual(sorted(mp.dependents(self.ws, ["dsend"])), ["dsend"])

    def test_a_crate_listed_before_the_one_it_depends_on_is_found(self):
        # cargo metadata lists members by name, not in dependency order: one
        # pass over the list would miss c (it comes before b).
        ws = mp.workspace(metadata([package("c", deps=["b"]), package("b", deps=["a"]),
                                    package("a")]))
        self.assertEqual(sorted(mp.dependents(ws, ["a"])), ["a", "b", "c"])

    def test_the_real_order_finds_dlisten_through_dtray(self):
        # The workspace's own metadata order (0.6.271): dlisten links
        # dstack-asio only through dtray, listed after it.
        order = ["dlink", "dstack", "dstack-audio-io", "dstack-resample", "dlisten",
                 "dstack-endpoint", "dtray", "dstack-asio", "dsend", "dstack-far"]
        by_name = {p["name"]: p for p in PACKAGES}
        ws = mp.workspace(metadata([by_name[n] for n in order]))
        self.assertEqual(sorted(mp.dependents(ws, ["dstack-asio"])),
                         ["dlisten", "dstack-asio", "dtray"])

    def test_dependents_are_found_through_another_crate(self):
        # dsend links dstack-resample only through dlink (and dstack-far).
        self.assertIn("dsend", mp.dependents(self.ws, ["dstack-resample"]))
        self.assertNotIn("dstack", mp.dependents(self.ws, ["dstack-resample"]))

    def test_a_dev_dependency_counts(self):
        ws = mp.workspace(metadata([package("a"), package("b", dev=["a"])]))
        self.assertEqual(sorted(mp.dependents(ws, ["a"])), ["a", "b"])

    def test_a_registry_dependency_of_the_same_name_does_not_count(self):
        # Only path dependencies are workspace crates.
        ws = mp.workspace(metadata([package("a"), package("b", outside=["a"])]))
        self.assertEqual(sorted(mp.dependents(ws, ["a"])), ["a"])

    def test_a_package_outside_the_workspace_fails(self):
        with self.assertRaisesRegex(mp.PlanError, "not workspace packages: nope"):
            mp.dependents(self.ws, ["dstack", "nope"])

    def test_a_package_listed_but_not_a_member_is_left_out(self):
        md = metadata()
        md["workspace_members"] = [p["id"] for p in PACKAGES if p["name"] != "dsend"]
        self.assertNotIn("dsend", mp.workspace(md))


class Targets(unittest.TestCase):
    def setUp(self):
        self.ws = mp.workspace(metadata())

    def test_hot_path_runs_only_where_dstack_is_tested(self):
        self.assertEqual(mp.cargo_targets(self.ws, ALL_BUT_LEAVES),
                         ["--lib", "--test", "hot_path"])
        # A dtray diff: no package has hot_path, and naming it would fail
        # cargo and count every mutant caught (#325).
        self.assertEqual(mp.cargo_targets(self.ws, ["dlisten", "dtray"]), ["--lib"])

    def test_the_resampler_timing_runs_with_its_crate(self):
        test_packages = sorted(mp.dependents(self.ws, ["dstack-resample"]))
        self.assertEqual(mp.cargo_targets(self.ws, test_packages),
                         ["--lib", "--test", "resample_timing"])

    def test_both_when_both_crates_are_tested(self):
        test_packages = sorted(mp.dependents(self.ws, ["dstack", "dstack-resample"]))
        self.assertEqual(mp.cargo_targets(self.ws, test_packages),
                         ["--lib", "--test", "hot_path", "--test", "resample_timing"])

    def test_a_bin_of_that_name_is_no_test_target(self):
        # `--test X` selects an integration test only; a bin or bench named
        # X would fail cargo (every mutant CAUGHT, #325).
        packages = [p for p in PACKAGES if p["name"] != "dstack-resample"]
        resample = package("dstack-resample")
        resample["targets"].append({"name": "resample_timing", "kind": ["bin"]})
        resample["targets"].append({"name": "resample_timing", "kind": ["bench"]})
        ws = mp.workspace(metadata(packages + [resample]))
        with self.assertRaisesRegex(mp.PlanError, "resample_timing"):
            mp.cargo_targets(ws, ["dstack"])

    def test_a_per_mutant_test_no_package_has_fails_the_plan(self):
        packages = [p for p in PACKAGES if p["name"] != "dstack-resample"]
        ws = mp.workspace(metadata(packages))
        with self.assertRaisesRegex(mp.PlanError, "resample_timing"):
            mp.cargo_targets(ws, ["dstack"])

    def test_whole_device_tests_never_run_per_mutant(self):
        args = mp.args_for(self.ws, ["dstack"])
        for t in ("system_clock", "link", "dtray_cli", "whole_path"):
            self.assertNotIn("--cargo-arg=%s" % t, args)


class Shards(unittest.TestCase):
    def test_one_shard_per_fourteen_mutants_rounded_up(self):
        self.assertEqual(mp.shard_count(1), 1)
        self.assertEqual(mp.shard_count(14), 1)
        self.assertEqual(mp.shard_count(15), 2)
        self.assertEqual(mp.shard_count(28), 2)
        self.assertEqual(mp.shard_count(29), 3)
        # PR #566's diff (run 48109081592).
        self.assertEqual(mp.shard_count(361), 26)

    def test_no_mutants_still_gives_one_shard(self):
        self.assertEqual(mp.shard_count(0), 1)

    def test_more_than_githubs_matrix_fails(self):
        self.assertEqual(mp.shard_count(256 * 14), 256)
        with self.assertRaisesRegex(mp.PlanError, "3585 mutants need 257 shards"):
            mp.shard_count(256 * 14 + 1)

    def test_no_shard_holds_more_than_its_share(self):
        # cargo-mutants' round-robin puts mutant i on shard i % n.
        for count in range(0, 400):
            n = mp.shard_count(count)
            biggest = max((count + n - 1 - k) // n for k in range(n))
            self.assertLessEqual(biggest, mp.PER_SHARD, count)


class Plan(unittest.TestCase):
    def test_a_dstack_diff(self):
        out = mp.plan(metadata(), mutants=mutants(*["dstack"] * 361))
        self.assertEqual(out["count"], 361)
        self.assertEqual(json.loads(out["shards"]), list(range(26)))
        self.assertEqual(out["args"].split(), [
            "--test-package=%s" % p for p in ALL_BUT_LEAVES
        ] + ["--cargo-arg=--lib", "--cargo-arg=--test", "--cargo-arg=hot_path"])

    def test_a_mixed_diff_tests_the_union(self):
        out = mp.plan(metadata(), mutants=mutants("dtray", "dstack-resample"))
        self.assertEqual(out["count"], 2)
        self.assertEqual(out["shards"], "[0]")
        packages = [a.split("=", 1)[1] for a in out["args"].split()
                    if a.startswith("--test-package=")]
        self.assertEqual(packages, sorted(mp.dependents(mp.workspace(metadata()),
                                                        ["dstack-resample"])))

    def test_an_empty_diff(self):
        out = mp.plan(metadata(), mutants=[])
        self.assertEqual(out, {"count": 0, "shards": "[0]", "args": ""})

    def test_the_full_sweeps_packages(self):
        out = mp.plan(metadata(), packages=["dstack", "dstack-audio-io", "dlink"])
        self.assertNotIn("count", out)
        self.assertIn("--test-package=dstack-audio-io", out["args"].split())
        self.assertIn("--cargo-arg=hot_path", out["args"].split())


class Main(unittest.TestCase):
    def run_main(self, argv):
        out, err = io.StringIO(), io.StringIO()
        with redirect_stdout(out), redirect_stderr(err):
            code = mp.main(argv)
        return code, out.getvalue(), err.getvalue()

    def files(self, md, ms):
        d = tempfile.mkdtemp()
        self.addCleanup(lambda: [os.remove(os.path.join(d, f)) for f in os.listdir(d)]
                        or os.rmdir(d))
        paths = []
        for name, value in (("metadata.json", md), ("mutants.json", ms)):
            path = os.path.join(d, name)
            with open(path, "w") as f:
                json.dump(value, f)
            paths.append(path)
        return paths

    def test_github_output_lines(self):
        md, ms = self.files(metadata(), mutants("dtray", "dtray", "dlisten"))
        code, out, err = self.run_main(["--metadata", md, "--mutants", ms])
        self.assertEqual((code, err), (0, ""))
        self.assertEqual(out.splitlines(), [
            "count=3",
            "shards=[0]",
            "args=--test-package=dlisten --test-package=dtray --cargo-arg=--lib",
        ])

    def test_an_empty_list_output_is_no_mutants(self):
        # cargo-mutants' --list --json prints nothing for a diff of excluded
        # files only (crates/dtray/src/panel_win.rs, 8.12.2026).
        md, ms = self.files(metadata(), [])
        with open(ms, "w") as f:
            f.write("\n")
        code, out, err = self.run_main(["--metadata", md, "--mutants", ms])
        self.assertEqual((code, err), (0, ""))
        self.assertEqual(out.splitlines(), ["count=0", "shards=[0]", "args="])

    def test_args_only(self):
        md, ms = self.files(metadata(), mutants("dtray"))
        code, out, _ = self.run_main(["--metadata", md, "--mutants", ms, "--args"])
        self.assertEqual((code, out),
                         (0, "--test-package=dlisten --test-package=dtray --cargo-arg=--lib\n"))

    def test_a_plan_error_exits_1_with_its_reason(self):
        md, ms = self.files(metadata(), mutants(*["dstack"] * (256 * 14 + 1)))
        code, out, err = self.run_main(["--metadata", md, "--mutants", ms])
        self.assertEqual((code, out), (1, ""))
        self.assertIn("split the PR", err)


if __name__ == "__main__":
    unittest.main()
