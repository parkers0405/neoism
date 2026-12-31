"""Check the release CLI on a disposable copy of the workspace manifest."""
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import tomllib

script = Path(__file__).resolve().with_name('release_version.py')
with tempfile.TemporaryDirectory() as root:
    manifest = Path(root) / 'Cargo.toml'
    shutil.copyfile(script.parents[1] / 'Cargo.toml', manifest)
    before = tomllib.loads(manifest.read_text(encoding='utf-8'))
    version = '123.45.67'
    subprocess.run([sys.executable, str(script), version], cwd=root, check=True)
    after = tomllib.loads(manifest.read_text(encoding='utf-8'))
    expected = before['workspace']
    expected['package']['version'] = version
    for dep in expected['dependencies'].values():
        if isinstance(dep, dict) and dep.get('path') in expected['members'] and 'version' in dep:
            dep['version'] = version
    if after != before:
        raise SystemExit('Release CLI did not update exactly the workspace and member pins')