"""Preparation/lab regression sources. Do not run as part of plan generation."""
import json
from pathlib import Path
import tempfile
import unittest

import prepare
import lab


class PreparationTests(unittest.TestCase):
    def test_symlink_regular_file_rejected(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            (root / "file").write_text("fixture")
            (root / "link").symlink_to(root / "file")
            with self.assertRaises(ValueError):
                prepare.regular_file(root / "link")
            (root / "directory").symlink_to(root, target_is_directory=True)
            with self.assertRaises(ValueError):
                prepare.regular_file(root / "directory/file")

    def test_verifier_infrastructure_is_not_a_false_reward(self):
        with tempfile.TemporaryDirectory() as temporary:
            job = Path(temporary)
            trial = job / "trial"
            trial.mkdir()
            result = {"task_name": "fixture", "finished_at": "fixture", "exception_info": {"type": "infra"},
                      "verifier_result": {"rewards": {"reward": 0}}}
            (trial / "result.json").write_text(json.dumps(result))
            with self.assertRaises(RuntimeError):
                lab.trial_result(job, "fixture")
            result["exception_info"] = None
            result["verifier_result"] = None
            (trial / "result.json").write_text(json.dumps(result))
            with self.assertRaises(RuntimeError):
                lab.trial_result(job, "fixture")

    def test_source_partial_patch_does_not_need_success_result(self):
        from neoism_harbor.replay import source_patch
        with tempfile.TemporaryDirectory() as temporary:
            job = Path(temporary)
            (job / "config.json").write_text(json.dumps({"tasks": [{"path": "/fixture"}], "n_attempts": 1}))
            trial = job / "trial"
            (trial / "agent").mkdir(parents=True)
            (trial / "config.json").write_text(json.dumps({"task": {"path": "/fixture"}}))
            captured = trial / "agent/model.patch"
            captured.write_text("partial fixture patch")
            self.assertEqual(source_patch(job, "fixture"), (captured, trial))
            (trial / "extra").mkdir()
            second = job / "second"
            second.mkdir()
            (second / "config.json").write_text((trial / "config.json").read_text())
            with self.assertRaises(ValueError):
                source_patch(job, "fixture")


if __name__ == "__main__":
    unittest.main()
