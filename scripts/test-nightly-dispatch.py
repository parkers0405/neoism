#!/usr/bin/env python3
import subprocess
import unittest
from unittest.mock import patch

from release_test_fixture import load_script

dispatcher = load_script('dispatch-nightly-release.py')


class NightlyDispatchTests(unittest.TestCase):
    def test_ref_lookup_errors_do_not_create_or_dispatch(self):
        with patch.object(dispatcher.subprocess, 'run', return_value=subprocess.CompletedProcess([], 1, '', 'HTTP 403')) as run:
            with self.assertRaises(RuntimeError):
                dispatcher.dispatch('owner/repo', 'v0.7.143-nightly.20261102.4', 'a' * 40)
            self.assertEqual(run.call_count, 1)

    def test_stable_and_unpinned_sources_are_rejected(self):
        for tag, sha in [('v0.7.143', 'a' * 40), ('v0.7.143-nightly.1', 'main')]:
            with self.assertRaises(ValueError):
                dispatcher.dispatch('owner/repo', tag, sha)


if __name__ == '__main__':
    unittest.main()