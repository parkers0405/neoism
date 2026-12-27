"""Update the service workspace version and its inline member pins, preserving formatting."""
import argparse
from pathlib import Path
import re
try:
    import tomllib
except ModuleNotFoundError:
    raise SystemExit('Set PYTHON to Python 3.11 or newer for release versioning')


def bump(text, version):
    expected = tomllib.loads(text)
    workspace = expected['workspace']
    workspace['package']['version'] = version
    pins = set()
    for name, dep in workspace['dependencies'].items():
        if isinstance(dep, dict) and dep.get('path') in workspace['members'] and 'version' in dep:
            dep['version'] = version
            pins.add(name)

    section = None
    lines = text.splitlines(keepends=True)
    for i, line in enumerate(lines):
        if line.lstrip().startswith('['):
            section = line.partition('#')[0].strip()
        key = line.partition('=')[0].strip()
        if ((section == '[workspace.package]' and key == 'version') or
                (section == '[workspace.dependencies]' and key in pins)):
            lines[i] = re.sub(r'(\bversion\s*=\s*")[^"]*"', lambda m: m[1] + version + '"', line, count=1)
    result = ''.join(lines)
    if tomllib.loads(result) != expected:
        raise ValueError('Unexpected Cargo.toml layout; refusing a partial version bump')
    return result


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('version')
    parser.add_argument('--dry-run', action='store_true')
    args = parser.parse_args()
    manifest = Path('Cargo.toml')
    updated = bump(manifest.read_text(encoding='utf-8'), args.version)
    print(f'Workspace and member pins -> {args.version}')
    if not args.dry_run:
        manifest.write_text(updated, encoding='utf-8')