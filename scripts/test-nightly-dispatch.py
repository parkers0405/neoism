#!/usr/bin/env python3
import subprocess
import unittest
from unittest.mock import patch

from release_test_fixture import load_script

dispatcher = load_script('dispatch-nightly-release.py')


class NightlyDispatchTests(unittest.TestCase):
    def test_initial_and_following_nightlies_share_scope_and_pin_source(self):
        sha = 'a' * 40
        for tag, previous in [
            ('v0.7.143-nightly.20261102.4', subprocess.CompletedProcess([], 1, '', 'HTTP 404')),
            ('v0.7.196-nightly.chat-first.20261227.1',
             subprocess.CompletedProcess([], 0, '{"object":{"sha":"' + 'b' * 40 + '"}}', '')),
        ]:
            with patch.object(dispatcher.subprocess, 'run', side_effect=[previous, None, None]) as run:
                dispatcher.dispatch('owner/repo', tag, sha)
                update = run.call_args_list[1].args[0]
                if 'PATCH' in update:
                    self.assertIn('force=false', update)
                else:
                    self.assertIn('ref=refs/heads/nightly-builds', update)
                command = run.call_args_list[-1].args[0]
                self.assertIn(f'release_tag={tag}', command)
                self.assertIn(f'source_ref={sha}', command)
                self.assertEqual(command[command.index('--ref') + 1], 'nightly-builds')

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