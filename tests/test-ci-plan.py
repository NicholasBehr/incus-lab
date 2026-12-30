"""Exercise the Actions planner without a cache, network or live systems."""
import importlib
import json
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

ci = importlib.import_module("ci-plan")


class Planner(unittest.TestCase):
    def setUp(self):
        self.groups = {"core": ["host-incus-lab", "inventory"],
                       "app": ["app", "app-offline"], "other": ["other"]}
        self.outputs = {n: [n] for checks in self.groups.values() for n in checks}
        self.other = {**self.outputs, "other": ["previous"]}

    def test_only_changed_test_runs(self):
        base = {**self.outputs, "app-offline": ["previous"]}
        matrix, prepared, _ = ci.plan(self.groups, self.outputs, [], base, [])
        self.assertEqual(matrix, [{"group": "app", "checks": ["app-offline"]}])
        self.assertFalse(prepared)

    def test_release_joins_closure_and_final_acceptance(self):
        matrix, jobs, _ = ci.plan(self.groups, self.outputs, [], self.other, ["app"])
        self.assertEqual(matrix, [{"group": "other", "checks": ["other"]}])
        self.assertEqual(jobs, [{"guest": "app", "checks": []}])
        matrix, jobs, _ = ci.plan(self.groups, self.outputs, [], {}, ["app"])
        self.assertEqual(jobs, [{"guest": "app", "checks": ["app"]}])
        self.assertEqual([job["group"] for job in matrix], ["core", "other"])

    def test_ambiguous_coverage_is_fatal(self):
        for groups in [{**self.groups, "extra": ["other"]}, {"app": ["app"]}]:
            with self.assertRaises(ValueError):
                ci.plan(groups, self.outputs, [], {}, [])
        with self.assertRaises(ValueError):
            ci.plan(self.groups, self.outputs, [], {}, ["unknown"])
        with self.assertRaises(ValueError):
            ci.plan(self.groups, {**self.outputs, "app": []}, [], {}, [])

    def test_no_baseline_and_no_cache_runs_every_check(self):
        matrix, _, _ = ci.plan(self.groups, self.outputs, [], {}, [])
        self.assertEqual({j["group"]: j["checks"] for j in matrix}, self.groups)

    @patch.object(ci, "cache_has_outputs")
    def test_cache_only_receives_pending_work(self, verify):
        for hit in [False, True]:
            verify.reset_mock()
            verify.return_value = (hit, "fixture")
            matrix, _, _ = ci.plan(self.groups, self.outputs, ["url", "key"], self.other, [])
            self.assertEqual(bool(matrix), not hit)
            verify.assert_called_once_with("url", "key", ["other"])

    def run_plan(self, event, verified, previous, changed=False, host="host-incus-lab"):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for name, directory, outputs in [("before", "nix-base", previous),
                                             ("after", "nix-source", self.outputs)]:
                gateway = root / directory / "hosts/gateway"
                gateway.mkdir(parents=True)
                (gateway / "VERSION").write_text("0.1.0")
                (root / f"{directory}-gateway.json").write_text('["a.drv", "b.drv"]')
                app = root / directory / "guests/app"
                app.mkdir(parents=True)
                version = "1.1.0" if changed and name == "after" else "1.0.0"
                (app / "VERSION").write_text(version)
                graph = {"guestReleases": {"app": {"image": version}},
                         "ciCheckOutputs": outputs, "ciHostSystem": host,
                         "ciCheckGroups": self.groups}
                (root / f"{name}.json").write_text(json.dumps(graph))
            with patch.dict(os.environ, {
                "RUNNER_TEMP": tmp, "GITHUB_EVENT_NAME": event, "GITHUB_REF": "refs/heads/main",
                "GITHUB_OUTPUT": str(root / "output"), "GITHUB_STEP_SUMMARY": str(root / "summary"),
                "BASE_VERIFIED": verified, "CI_CACHE_NAME": "", "CI_CACHE_PUBLIC_KEY": "",
            }):
                ci.main()
            return dict(line.split("=", 1) for line in (root / "output").read_text().splitlines())

    def test_gateway_transitive_change_requires_version(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for tree in ["nix-base", "nix-source"]:
                gateway = root / tree / "hosts/gateway"
                gateway.mkdir(parents=True)
                (gateway / "VERSION").write_text("1.0.0")
                (root / f"{tree}-gateway.json").write_text(json.dumps(["same.drv", tree + ".drv"]))
            with self.assertRaisesRegex(ValueError, "Bump"):
                ci.gateway_changed(root)
            (root / "nix-source/hosts/gateway/VERSION").write_text("1.0.1")
            self.assertTrue(ci.gateway_changed(root))

    def test_release_only_on_main(self):
        before = {**self.outputs, "app-offline": ["old"]}
        for event in ["push", "pull_request"]:
            result = self.run_plan(event, "true", before, True)
            self.assertEqual(json.loads(result["guests"]), ["app"])
            self.assertEqual(json.loads(result["prepare"]), event == "push")
            self.assertEqual(json.loads(result["has_builds"]), event == "pull_request")

    def test_inventory_and_trust(self):
        before = {**self.outputs, "inventory": ["old"]}
        result = self.run_plan("push", "true", before)
        self.assertEqual(json.loads(result["matrix"])["include"], [{"group": "core", "checks": ["inventory"]}])
        self.assertEqual(result["guests"], "[]")
        self.assertEqual(result["system_path"], "host-incus-lab")
        self.assertEqual(self.run_plan("push", "false", self.outputs)["has_builds"], "true")
        self.assertEqual(self.run_plan("push", "true", self.outputs)["has_builds"], "false")
        with self.assertRaises(ValueError):
            self.run_plan("push", "true", self.outputs, host="wrong")


if __name__ == "__main__":
    unittest.main()
