"""Run with: python3 -m unittest discover -s scripts -p test_silly_words.py"""

import importlib.util
import json
import subprocess
import sys
import unittest
from pathlib import Path


spec = importlib.util.spec_from_file_location("silly_words", Path(__file__).with_name("silly-words.py"))
module = importlib.util.module_from_spec(spec)
spec.loader.exec_module(module)


class WordFilterTests(unittest.TestCase):
    def test_scan_from_stdin_reports_counts_without_replacing(self):
        result = subprocess.run(
            [sys.executable, str(Path(module.__file__)), "--scan"],
            input="DAMN damn dammit! class cumulative\nclusterfuck sh1tty\n",
            text=True, capture_output=True, check=True,
        )
        self.assertEqual(json.loads(result.stdout), {
            "damn": 2, "dammit": 1, "clusterfuck": 1, "sh1tty": 1,
        })


if __name__ == "__main__":
    unittest.main()