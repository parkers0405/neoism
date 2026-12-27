#!/usr/bin/env python3
"""Exercise staging with fixtures or opt-in existing binaries, never launch the app."""
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch


from release_test_fixture import load_script


class RuneStaging(unittest.TestCase):
    def test_engine_cache_only_from_successful_ancestor_release_push(self):
        engine = load_script('previous-engine.py')
        run = dict(id=123, head_repository={'full_name': 'owner/repo'}, head_branch='v1.2.3',
                   head_sha='previous', event='push', conclusion='success', path='.github/workflows/release-neoism.yml')
        def lookup(status='ahead', **changes):
            replies = iter([{'tag_name': 'v1.2.3'}, {'sha': 'previous'}, {'status': status},
                            {'workflow_runs': [{**run, **changes}]}])
            return engine.previous('owner/repo', 'current', lambda _: next(replies))
        self.assertEqual(lookup(), 123)
        self.assertIsNone(lookup(status='diverged'))
        self.assertIsNone(lookup(head_sha='different'))
        self.assertIsNone(lookup(head_repository={'full_name': 'fork/repo'}))
        self.assertIsNone(lookup(event='pull_request'))
        self.assertIsNone(lookup(conclusion='failure'))

    def test_handoff_requires_the_current_checkout_and_exact_bytes(self):
        release = load_script('build-rune-release.py')
        with tempfile.TemporaryDirectory() as tmp, patch.object(subprocess, 'check_output', return_value='a' * 40) as head:
            release.ROOT = root = Path(tmp)
            release.ARTIFACTS = root / 'native'
            release.RUNE_TARGET = root / 'rune'
            release.SERVICE_DIR = root / 'services'
            (root / 'Cargo.toml').write_text('[workspace.package]\nversion="1.2.3"\n')
            for component in ('app', 'services'):
                files = release.component_files(component)
                for path in files:
                    path.parent.mkdir(exist_ok=True, parents=True)
                    path.write_bytes(b'fixture')
                release.transfer(component)
                for path in files:
                    path.unlink()
                head.return_value = 'b' * 40
                with self.assertRaises(ValueError):
                    release.transfer(component, receive=True)
                head.return_value = 'a' * 40
                (root / 'Cargo.toml').write_text('[workspace.package]\nversion="1.2.30"\n')
                with self.assertRaises(ValueError):
                    release.transfer(component, receive=True)
                (root / 'Cargo.toml').write_text('[workspace.package]\nversion="1.2.3"\n')
                release.transfer(component, receive=True)
                self.assertTrue(all(path.read_bytes() == b'fixture' for path in files))
                (root / 'target/handoff' / component / files[0].name).write_bytes(b'wrong')
                with self.assertRaises(ValueError):
                    release.transfer(component, receive=True)

    @unittest.skipUnless(os.environ.get('NEOISM_TEST_STAGING_SERVICES'), 'requires existing native artifacts')
    def test_unsigned_payload(self):
        release = load_script('build-rune-release.py')
        with tempfile.TemporaryDirectory() as tmp:
            release.DIST = Path(tmp) / 'payload'
            docs = release.ROOT / 'vendor/neoism-docs'
            source = Path(tmp) / 'docs'
            shutil.copytree(docs, source, ignore=shutil.ignore_patterns('.git', 'dist', 'node_modules'))
            (source / 'node_modules').symlink_to(docs / 'node_modules', target_is_directory=True)
            subprocess.run(['npm', 'run', 'build'], cwd=source, check=True)
            release.stage(release.ARTIFACTS / release.GHOSTTY,
                          service_dir=Path(os.environ['NEOISM_TEST_STAGING_SERVICES']),
                          docs_artifact=source / 'dist')
            subprocess.run([sys.executable, release.ROOT / 'scripts/package-rune-release.py', '--check-staging'],
                           env={**os.environ, 'NEOISM_RELEASE_DIST': str(release.DIST)}, check=True)

    def test_missing_bundle_stops_before_provisioning(self):
        release = load_script('build-rune-release.py')
        with tempfile.TemporaryDirectory() as tmp, patch.object(sys, 'argv', ['release']), \
                patch.object(release, 'build_ghostty') as provision, patch.object(release, 'run') as run:
            release.ROOT = Path(tmp)
            docs = release.ROOT / 'vendor/neoism-docs'
            docs.mkdir(parents=True)
            (docs / 'manifest.json').touch()
            with self.assertRaisesRegex(SystemExit, 'bundle/content.json.*make docs-init'):
                release.main()
            provision.assert_not_called()
            run.assert_not_called()

    def test_custom_target_not_reuse_override_for_fresh_builds(self):
        with tempfile.TemporaryDirectory() as tmp, patch.dict(os.environ, {
                'CARGO_TARGET_DIR': tmp, 'NEOISM_SERVICES_DIR': 'stale'}):
            release = load_script('build-rune-release.py')
            self.assertEqual(release.SERVICE_DIR, Path(tmp).resolve() / 'release')

    def test_updater_layout_and_stale_browser_removal(self):
        release = load_script('build-rune-release.py')
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            release.DIST = dist = root / 'dist'
            release.RUNE_TARGET = root / 'app'
            release.SERVICE_DIR = root / 'services'
            release.ARTIFACTS = root / 'artifacts'
            helper = 'neoism-update-helper' + release.SUFFIX
            library = release.ARTIFACTS / release.GHOSTTY
            app = release.RUNE_TARGET / 'release' / ('neoism-rune' + release.SUFFIX)
            stale = dist / 'web/app/stale.js'
            services = [release.SERVICE_DIR / (name + release.SUFFIX) for name in release.SERVICES]
            for path in [app, *services, release.SERVICE_DIR / helper, library, release.ARTIFACTS / 'ghostty/LICENSE', stale]:
                path.parent.mkdir(exist_ok=True, parents=True)
                path.write_text(path.name)
            with patch.object(release, 'run') as run:
                release.stage(library)
                run.assert_called_once_with('node', release.ROOT / 'scripts/build-docs.mjs', '--out', dist / 'resources/docs')
            self.assertFalse(stale.exists())
            self.assertEqual((dist / ('neoism' + release.SUFFIX)).read_text(), app.name)
            for path in [library, *services]:
                self.assertEqual((dist / path.name).read_text(), path.name)
            self.assertEqual((dist / 'web/native' / helper).read_text(), helper)
            self.assertEqual(json.loads((dist / 'web/app/manifest.json').read_text()), {'runtime': 'rune', 'entry': None, 'files': {}})
            for marker in ['web/index.html', 'web/agent-gui/index.html']:
                self.assertEqual((dist / marker).read_bytes(), release.MARKER)


if __name__ == '__main__':
    unittest.main()