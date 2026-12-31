"""Offline filesystem, artifact integrity and ledger locking checks."""
from contextlib import ExitStack
from decimal import Decimal
import importlib.util
import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

SOURCE = Path(__file__).resolve().parents[1]


def module(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    assert spec is not None and spec.loader is not None
    value = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(value)
    return value


readiness = module("public_readiness_fixture", SOURCE / "readiness.py")
with patch.dict(sys.modules, {"readiness": readiness}):
    runner = module("public_runner_fixture", SOURCE / "run.py")


class RunnerSafety(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name).resolve()
        self.runs = self.root / "runs"
        self.stack = ExitStack()
        self.addCleanup(self.stack.close)
        for name, value in (("ROOT", self.root), ("RUNS", self.runs),
                            ("LEDGER", self.runs / "public-ledger.json"),
                            ("LOCK", self.runs / "public-ledger.lock")):
            self.stack.enter_context(patch.object(runner, name, value))
        self.protocol = {"dataset": {"commit": "dataset-commit"}, "model": {"id": "locked-model"},
                         "harnesses": {"a": {"class": "fixture:A"}}}
        self.slots = []
        for index in range(2):
            slot = {"slot": f"{index + 1:03d}-a", "task": f"task-{index}", "harness": "a", "attempt": 1,
                    "job_config": f".cache/job-{index}.json", "regrade_config": f".cache/regrade-{index}.json"}
            self.slots.append(slot)
            source = {"job_name": "job-" + str(index), "jobs_dir": str(self.runs / "hard51"),
                      "n_attempts": 1, "n_concurrent_trials": 1, "retry": {"max_retries": 0},
                      "environment": {"type": "docker"},
                      "agents": [{"import_path": "fixture:A", "model_name": "anthropic/locked-model",
                                  "extra_allowed_hosts": ["api.anthropic.com"], "kwargs": {}}],
                      "tasks": [{"path": str(self.root / ".cache/hard51" / slot["task"])}]}
            runner.atomic_json(self.root / slot["job_config"], source)

    def runtime_result(self):
        return {"accounting_complete": True, "inference_started": True, "observed_models": ["locked-model"],
                "tokens": {"input_uncached": 2, "cache_read": 3, "cache_write": 5, "input_total": 10, "output_total": 7},
                "estimated_cost_usd": 2, "reserved_cost_usd": 0, "reported_cost_usd": 1.9, "status": "completed"}

    def test_config_override_multi_task_retry_and_path_escape_rejected(self):
        source_path = self.root / self.slots[0]["job_config"]
        original = runner.load(source_path)
        overrides = [{"n_attempts": 2}, {"n_concurrent_trials": 2}, {"retry": {"max_retries": 1}},
                     {"tasks": original["tasks"] * 2}, {"datasets": []}, {"job_name": "../escape"}]
        for change in overrides:
            runner.atomic_json(source_path, dict(original, **change))
            with self.subTest(change=change), self.assertRaises(ValueError):
                runner.checked_config(self.slots[0], self.protocol)
        with self.assertRaises(ValueError):
            runner.safe_path(self.root / "../outside")

    def test_source_collection_rejects_unknown_models_capture_and_accounting(self):
        config_path = self.root / self.slots[0]["job_config"]
        config = runner.load(config_path)
        job = runner.job_path(config)
        agent = job / "trial-one/agent"
        agent.mkdir(parents=True)
        patch_path = agent / "model.patch"
        patch_path.write_text("")
        recovery = {"patch_capture": {"status": "passed", "sha256": runner.sha256(patch_path)}, "private_cleanup": "passed"}
        runner.atomic_json(agent / "recovery.json", recovery)
        runner.atomic_json(agent.parent / "result.json", {"finished_at": runner.now(), "verifier_result": {"rewards": {"reward": 1}}})
        for mutation in ({"observed_models": ["drift"]}, {"accounting_complete": False},
                         {"tokens": {"input_total": 1}}, {"estimated_cost_usd": 11},
                         {"inference_started": None}):
            runner.atomic_json(agent / "eval-result.json", dict(self.runtime_result(), **mutation))
            with self.subTest(mutation=mutation), self.assertRaises(ValueError):
                runner.collect_source(job, "locked-model", Decimal(10))
        runner.atomic_json(agent / "eval-result.json", self.runtime_result())
        runner.atomic_json(agent / "recovery.json", dict(recovery, private_cleanup="failed"))
        with self.assertRaises(ValueError):
            runner.collect_source(job, "locked-model", Decimal(10))

    def test_pristine_infra_error_distinct_from_failed_solve(self):
        path = self.root / "result.json"
        runner.atomic_json(path, {"finished_at": runner.now(), "verifier_result": {"rewards": {"reward": 0}}})
        self.assertEqual(runner.grade(path), {"status": "failed", "reward": 0})
        runner.atomic_json(path, {"finished_at": runner.now(), "verifier_result": {"rewards": {"reward": 1}}, "exception_info": {"exception_type": "VerifierTimeout"}})
        self.assertEqual(runner.grade(path), {"status": "infra_error", "reward": None})
        self.assertEqual(runner.grade(self.root / "missing"), {"status": "infra_error", "reward": None})

    def test_flock_excludes_second_writer(self):
        with runner.locked_ledger():
            with self.assertRaises(ValueError):
                with runner.locked_ledger():
                    self.fail("second writer acquired the ledger")


class ReadinessEvidence(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)

    def test_actual_hashed_verifier_reward_cannot_be_replaced_by_job_label(self):
        directory = self.root / "job-audit"
        source = directory / "jobs/oracle-one"
        result_path = source / "trial/result.json"
        result_path.parent.mkdir(parents=True)
        config_path = directory / "configs/oracle-one.json"
        config_path.parent.mkdir()
        config = {"job_name": source.name, "jobs_dir": str(source.parent), "n_attempts": 1, "n_concurrent_trials": 1,
                  "retry": {"max_retries": 0}, "tasks": [{"path": str(self.root / ".cache/task-0")}],
                  "agents": [{"import_path": "neoism_harbor.probe:CaptureOracleAgent"}]}
        config_path.write_text(json.dumps(config))
        result = {"task_name": "task-0", "finished_at": "2026-01-01T00:00:00Z", "verifier_result": {"rewards": {"reward": 1}}}
        result_path.write_text(json.dumps(result))
        report = {"config_hashes": {str(config_path.relative_to(directory)): readiness.digest(config_path)},
                  "artifact_hashes": {str(result_path.relative_to(directory)): readiness.digest(result_path)}}
        job = {"task": "task-0", "source_job": str(source), "expected_reward": 1, "observed_reward": 1}
        readiness.validate_recorded_job("oracle", job, report, directory / "evidence.json", self.root)
        result["verifier_result"]["rewards"]["reward"] = 0
        result_path.write_text(json.dumps(result))
        report["artifact_hashes"][str(result_path.relative_to(directory))] = readiness.digest(result_path)
        with self.assertRaises(ValueError):
            readiness.validate_recorded_job("oracle", job, report, directory / "evidence.json", self.root)


if __name__ == "__main__":
    unittest.main()
