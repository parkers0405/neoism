import importlib.util
from pathlib import Path
import sys
import unittest
from unittest.mock import patch


SPEC = importlib.util.spec_from_file_location("neoism_profiler", Path(__file__).with_name("profile-neoism-processes.py"))
profiler = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = profiler
SPEC.loader.exec_module(profiler)


class CollectorTests(unittest.TestCase):
    def test_pipe_drains_while_caller_is_not_reading(self):
        with patch.object(profiler, "MAX_BYTES", 100000):
            collector = profiler.Collector([sys.executable, "-c", "print('x' * 300000)"])
            # wait() before finish() would deadlock with an undrained pipe.
            collector.process.wait(timeout=5)
            text, code, timed_out = collector.finish(1)
        self.assertEqual(len(text), 100000)
        self.assertTrue(collector.truncated)
        self.assertEqual(code, 0)
        self.assertFalse(timed_out)


if __name__ == "__main__":
    unittest.main()