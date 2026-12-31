#!/usr/bin/env python3
"""Exercise the dispatch CLI with no credentials or GitHub CLI available."""
from pathlib import Path
import subprocess
import sys
import tempfile

script = Path(__file__).resolve().with_name('dispatch-nightly-release.py')
with tempfile.TemporaryDirectory() as root:
    result = subprocess.run(
        [sys.executable, str(script)], cwd=root, capture_output=True, text=True,
        env={'PATH': root, 'GH_REPO': 'owner/repo', 'GITHUB_SHA': 'main',
             'GITHUB_REF_NAME': 'v0.7.143-nightly.1'},
    )
    if not result.returncode or 'An exact source commit is required' not in result.stderr:
        raise SystemExit('Dispatch CLI did not reject a mutable source reference')