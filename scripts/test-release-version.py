"""Exercise the release manifest rewrite in memory, without Cargo or Git."""
from pathlib import Path
import tomllib
import unittest

from release_version import bump


class ReleaseVersion(unittest.TestCase):
    def test_only_workspace_and_member_pins_change(self):
        source = (Path(__file__).resolve().parents[1] / 'Cargo.toml').read_text(encoding='utf-8')
        before = tomllib.loads(source)
        version = '123.45.67'
        after = tomllib.loads(bump(source, version))
        self.assertEqual(after['workspace']['package']['version'], version)
        self.assertEqual(after['workspace']['metadata'], before['workspace']['metadata'])
        self.assertEqual(after['patch'], before['patch'])
        pins = [dep for dep in after['workspace']['dependencies'].values()
                if isinstance(dep, dict) and dep.get('path') in before['workspace']['members'] and 'version' in dep]
        self.assertTrue(pins)
        self.assertEqual({dep['version'] for dep in pins}, {version})
        print(f'Checked {len(pins)} local workspace pins')

    def test_unknown_layout_fails_instead_of_partially_updating(self):
        with self.assertRaisesRegex(ValueError, 'partial'):
            bump("[workspace.package]\nversion = '0.1.0'\n[workspace.dependencies]\n", '1.0.0')


if __name__ == '__main__':
    unittest.main()