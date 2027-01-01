"""File-backed admission contracts."""

from datetime import datetime, timedelta, timezone
import hashlib
import json
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from neoism_harbor import common


def save(path, value):
    path.write_text(json.dumps(value))
    return hashlib.sha256(path.read_bytes()).hexdigest()


class AdmissionContracts(unittest.TestCase):
    def fixture(self, root):
        save(root / "protocol.json", {"dataset": {"commit": "pinned"}})
        config_sha = save(root / "config.json", {"job": "one"})
        plan_sha = save(root / "plan.json", {"trials": [{"slot": "001-neoism", "job_config": "config.json"}]})
        approval = {"approved": True, "budget_control_verified": True, "maximum_api_cost_usd": 100,
                    "maximum_trial_api_cost_usd": 10, "dataset_commit": "pinned", "model": common.MODEL,
                    "attempts": 1, "plan_sha256": plan_sha,
                    "expires_at": (datetime.now(timezone.utc) + timedelta(hours=1)).isoformat()}
        approval_path = root / "approval.json"
        approval_sha = save(approval_path, approval)
        admission_path = root / "admission.json"
        save(admission_path, {"slot": "001-neoism", "plan_sha256": plan_sha,
                              "source_config_sha256": config_sha, "approval_sha256": approval_sha,
                              "maximum_api_cost_usd": 10})
        return approval_path, admission_path

    def test_admission_is_single_use(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            approval, admission = self.fixture(root)
            with patch.object(common, "ROOT", root), patch.dict(os.environ, {"NEOISM_PUBLIC_EVAL_ALLOW_INFERENCE": "1"}):
                document, reservation = common.require_authorization(approval, admission)
                self.assertEqual(reservation["maximum_api_cost_usd"], 10)
                self.assertEqual(document["model"], common.MODEL)
                with self.assertRaises(FileExistsError):
                    common.require_authorization(approval, admission)

    def test_expiry_wrong_plan_and_excess_reservation_rejected(self):
        for mutation in ("expiry", "plan", "reservation"):
            with self.subTest(mutation=mutation), tempfile.TemporaryDirectory() as temporary:
                root = Path(temporary)
                approval, admission = self.fixture(root)
                if mutation == "expiry":
                    document = json.loads(approval.read_text())
                    document["expires_at"] = "2000-01-01T00:00:00Z"
                    save(approval, document)
                elif mutation == "plan":
                    save(root / "plan.json", {"trials": []})
                else:
                    document = json.loads(admission.read_text())
                    document["maximum_api_cost_usd"] = 11
                    save(admission, document)
                with patch.object(common, "ROOT", root), patch.dict(os.environ, {"NEOISM_PUBLIC_EVAL_ALLOW_INFERENCE": "1"}):
                    with self.assertRaises(RuntimeError):
                        common.require_authorization(approval, admission)
                self.assertFalse(Path(str(admission) + ".consumed").exists())


if __name__ == "__main__":
    unittest.main()
