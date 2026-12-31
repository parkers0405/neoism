#!/usr/bin/env python3
"""Offline Ghostty provisioning tests. No external tools, services or release tree."""
import contextlib
import hashlib
import io
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

from release_test_fixture import load_script


class GhosttyTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory(prefix='fresh checkout ')
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.pin = json.loads(Path(__file__).resolve().parents[1].joinpath('packaging/ghostty-pin.json').read_text())
        self.pin['arocc']['sha256'] = hashlib.sha256(b'archive').hexdigest()
        for release in self.pin['zig'].values():
            self.assertRegex(release['sha256'], '^[0-9a-f]{64}$')
            release['sha256'] = hashlib.sha256(b'archive').hexdigest()
        (self.root / 'packaging').mkdir()
        self.manifest = self.root / 'packaging/ghostty-pin.json'
        self.manifest.write_text(json.dumps(self.pin))
        self.download = b'archive'
        self.library = b'library'
        patch = mock.patch.object(subprocess, 'run', side_effect=self.command)
        self.commands = patch.start()
        self.addCleanup(patch.stop)
        quiet = contextlib.redirect_stdout(io.StringIO())
        quiet.__enter__()
        self.addCleanup(quiet.__exit__, None, None, None)

    def configure(self, system='Linux', machine='AMD64'):
        with mock.patch('platform.system', return_value=system), mock.patch('platform.machine', return_value=machine):
            self.b = load_script('build-rune-release.py')
        self.b.ROOT = self.root
        self.b.ARTIFACTS = self.root / machine / system
        self.b.DIST = self.root / 'never-stage'

    def command(self, args, cwd=None, **kwargs):
        if args[0] in ('curl', 'curl.exe'):
            Path(args[args.index('--output') + 1]).write_bytes(self.download)
        elif args[:2] == ['git', 'init']:
            self.assertIn(self.b.ARTIFACTS, Path(args[-1]).parents)
            Path(args[-1]).mkdir()
        elif args[:2] == ['git', 'fetch']:
            self.assertEqual(args[-2:], [self.pin['repository'], self.pin['revision']])
        elif args[0] == 'git' and 'checkout' in args:
            self.assertEqual(args[-2:], ['--detach', self.pin['revision']])
            (cwd / 'LICENSE').write_text('MIT')
        elif args[0] == 'tar':
            self.assertEqual(Path(args[2]).read_bytes(), b'archive')
            if Path(args[2]).name == 'arocc.tar.gz':
                (Path(args[-1]) / 'build.zig.zon').touch()
            else:
                (Path(args[-1]) / ('zig' + self.b.SUFFIX)).touch()
        elif args[1] == 'build' and Path(args[0]).is_file():
            self.assertTrue((cwd / 'zig-pkg' / self.pin['arocc']['package'] / 'build.zig.zon').is_file())
            self.assertIn('-Demit-lib-vt', args)
            self.assertIn('-Demit-xcframework=false', args)
            self.assertEqual('-Dcpu=baseline' in args, self.b.SYSTEM == 'linux' and self.b.ARCH == 'x86_64')
            directory = cwd / 'zig-out' / ('bin' if self.b.SYSTEM == 'windows' else 'lib')
            directory.mkdir(parents=True)
            (directory / self.b.GHOSTTY).write_bytes(self.library)
        else:
            self.fail(f'unexpected subprocess: {args}')
        return subprocess.CompletedProcess(args, 0)

    def test_fresh_bootstrap_and_offline_cache(self):
        for system, name in [('Linux', 'libghostty-vt.so'), ('Darwin', 'libghostty-vt.dylib'), ('Windows', 'ghostty-vt.dll')]:
            for machine in ('AMD64', 'arm64'):
                with self.subTest(system=system, machine=machine):
                    self.configure(system, machine)
                    out = io.StringIO()
                    with mock.patch.object(sys, 'argv', ['release', '--ghostty-only', '--print-ghostty-path']), \
                            contextlib.redirect_stdout(out), contextlib.redirect_stderr(io.StringIO()):
                        self.b.main()
                    expected = self.b.ARTIFACTS / name
                    self.assertEqual(out.getvalue().strip(), str(expected))
                    self.assertEqual(expected.read_bytes(), self.library)
                    self.assertEqual((expected.parent / 'LICENSE.ghostty').read_text(), 'MIT')
                    self.assertFalse(self.b.DIST.exists())
                    self.commands.reset_mock()
                    self.assertEqual(self.b.build_ghostty(), expected)
                    self.commands.assert_not_called()

    def test_corruption_rebuilds_and_failed_build_does_not_publish(self):
        self.configure()
        output = self.b.build_ghostty()
        output.write_bytes(b'stale')
        self.assertEqual(self.b.build_ghostty().read_bytes(), self.library)
        (output.parent / 'LICENSE.ghostty').write_text('wrong')
        self.library = b''
        with self.assertRaisesRegex(SystemExit, 'missing or empty'):
            self.b.build_ghostty()
        self.assertEqual(output.read_bytes(), b'library')

    def test_reject_bad_archive_before_extraction(self):
        self.configure()
        self.download = b'corrupt'
        with self.assertRaisesRegex(SystemExit, 'checksum mismatch'):
            self.b.build_ghostty()
        self.assertFalse(any(c.args[0][0] == 'tar' for c in self.commands.call_args_list))
        self.assertFalse((self.b.ARTIFACTS / self.b.GHOSTTY).exists())

    def test_reject_unsupported_host_and_binding_drift_before_fetch(self):
        self.configure(machine='s390x')
        with self.assertRaisesRegex(SystemExit, 's390x-linux'):
            self.b.build_ghostty()
        self.configure()
        self.manifest.write_text(json.dumps(dict(self.pin, revision='0' * 40)))
        with self.assertRaisesRegex(SystemExit, 'bindings.rs'):
            self.b.build_ghostty()
        self.commands.assert_not_called()


if __name__ == '__main__':
    unittest.main()