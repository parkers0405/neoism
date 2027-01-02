#!/usr/bin/env python3
"""Build, stage, test and package the Neoism release bundle on the current platform.

The app is the Rune frontend (`rune/app`), shipped under the name every installer, updater
and desktop integration already knows: `neoism`. Beside it go the services it starts (the
workspace daemon, the agent CLI and the legacy updater bridge), the terminal engine (libghostty-vt),
the update helper, the docs site and the notices.

The staged tree keeps the layout deployed updaters validate before they will install a
bundle: the four executables by name, `web/index.html`, `web/agent-gui/index.html`,
`web/app/manifest.json`, `web/native/` (libraries and the update helper) and
`resources/docs`. `NEOISM_RELEASE_DIST` moves staging for both archives and MSI.

`--test-app-only` runs the complete release-mode app suite without services or packaging.
`--ghostty-only` prepares the pinned terminal engine for source builds.
`--install-linux` installs the checked Linux bundle locally after packaging.
"""
import contextlib
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import shutil
import subprocess
import sys
import tempfile
import time

ROOT = Path(__file__).resolve().parent.parent
DIST = Path(os.environ.get('NEOISM_RELEASE_DIST') or ROOT / 'target/rune-dist').resolve()
ARTIFACTS = ROOT / 'target/rune-artifacts'
RUNE = ROOT / 'rune/app'
# Where the app's own workspace builds; a developer's machine may already have one elsewhere.
RUNE_TARGET = Path(os.environ.get('NEOISM_RUNE_TARGET') or RUNE / 'target').resolve()
# The freshly built services; a dry run may point at an installed set instead.
SERVICE_TARGET = Path(os.environ.get('CARGO_TARGET_DIR') or ROOT / 'target').resolve()
SERVICE_DIR = SERVICE_TARGET / 'release'
SYSTEM = {'Linux': 'linux', 'Darwin': 'macos', 'Windows': 'windows'}[platform.system()]
MACHINE = platform.machine().lower()
ARCH = {'arm64': 'aarch64', 'amd64': 'x86_64', 'x64': 'x86_64'}.get(MACHINE, MACHINE)
SUFFIX = '.exe' if SYSTEM == 'windows' else ''
GHOSTTY = {'linux': 'libghostty-vt.so', 'macos': 'libghostty-vt.dylib', 'windows': 'ghostty-vt.dll'}[SYSTEM]
ENV = {**os.environ, 'CARGO_PROFILE_RELEASE_DEBUG': '0', 'CARGO_PROFILE_RELEASE_LTO': os.environ.get('CARGO_PROFILE_RELEASE_LTO', 'thin'), 'CARGO_PROFILE_RELEASE_CODEGEN_UNITS': '16'}
SERVICES = ['neoism-workspace-daemon', 'neoism-agent', 'neoism-agent-lua-runner']
LICENSES = [
    ('rune/app/assets/fonts/LICENSE.CascadiaCode', 'CascadiaCode.txt'),
    ('rune/app/assets/fonts/LICENSE.SymbolsNerdFont', 'SymbolsNerdFontMono.txt'),
    ('rune/app/assets/fonts/OFL.GeistMono.txt', 'Geist-OFL.txt'),
    ('rune/app/assets/fonts/OFL.PressStart2P.txt', 'PressStart2P-OFL.txt'),
    ('vendor/blaze-compat/icu_collator_data-2.4.0/LICENSE', 'ICU4X.txt'),
    ('vendor/blaze-compat/licenses/Tantivy.txt', 'Tantivy.txt'),
    ('vendor/blaze-compat/licenses/Tantivy-AUTHORS.txt', 'Tantivy-AUTHORS.txt'),
    ('vendor/blaze-compat/licenses/Turso.txt', 'Turso.txt'),
]
MARKER = b'<!-- Neoism native runtime resources; no browser UI. -->\n'


def run(*command, cwd=ROOT, env=None):
    command = [str(part) for part in command]
    label = ' '.join(command)
    start = time.monotonic()
    print(f'::group::{label}' if os.environ.get('GITHUB_ACTIONS') else f'$ {label}', flush=True)
    try:
        subprocess.run(command, cwd=cwd, env=env or ENV, check=True,
                       stdout=sys.stderr if sys.stdout is sys.stderr else None)
    finally:
        if os.environ.get('GITHUB_ACTIONS'):
            print('::endgroup::', flush=True)
            if os.environ.get('GITHUB_STEP_SUMMARY'):
                with open(os.environ['GITHUB_STEP_SUMMARY'], 'a', encoding='utf-8') as summary:
                    print(f'- {time.monotonic() - start:.1f}s: `{label}`', file=summary)


def sha256(path):
    # Source launches also use this downloader with macOS system Python (<3.11).
    digest = hashlib.sha256()
    with path.open('rb') as source:
        for chunk in iter(lambda: source.read(1024 * 1024), b''):
            digest.update(chunk)
    return digest.hexdigest()


def download_pinned(url, destination, digest, work, *, zig_mirrors=True):
    """Only complete bytes matching the reviewed pin are kept, whichever mirror serves them.
    The mirrors are the ones ziglang.org lists; trust comes from the pinned SHA-256."""
    if destination.exists() and sha256(destination) == digest:
        return
    name = url.rsplit('/', 1)[-1]
    pending = work / 'zig.part'
    failures = []
    sources = [url]
    if zig_mirrors:
        sources.extend([f'https://pkg.hexops.org/zig/{name}?source=neoism', f'https://ziglang.freetls.fastly.net/{name}?source=neoism'])
    for source in sources:
        host = source.split('/')[2]
        print(f'Downloading {name} from {host}…', flush=True)
        # Bound stalled mirrors without cutting off a slow, progressing 100 MB transfer.
        result = subprocess.run(['curl.exe' if SYSTEM == 'windows' else 'curl', '-q', '--fail', '--location', '--silent', '--show-error',
            '--connect-timeout', '15', '--max-time', '600', '--speed-limit', '1024', '--speed-time', '30', '--output', str(pending), source])
        if result.returncode == 0 and sha256(pending) == digest:
            pending.replace(destination)
            return
        failures.append(f'{host}: ' + ('checksum mismatch' if result.returncode == 0 else f'curl exited {result.returncode}'))
        pending.unlink(missing_ok=True)
    raise SystemExit('Could not download the pinned Zig toolchain: ' + '; '.join(failures))


def ghostty_stamp(output, license_file, pin, target):
    return json.dumps({'target': target, 'pin': pin, 'library': sha256(output),
                       'license': sha256(license_file)}, sort_keys=True)


def build_ghostty():
    """The terminal engine at its pinned revision, with its pinned Zig."""
    pin = json.loads((ROOT / 'packaging/ghostty-pin.json').read_text())
    revision = pin['revision']
    bindings = (RUNE / 'src/ghostty/bindings.rs').read_text(encoding='utf-8').splitlines()[0]
    if not re.fullmatch('[0-9a-f]{40}', revision) or revision not in bindings:
        sys.exit('Ghostty revision must match the generated Rune bindings.rs header')
    target = f'{ARCH}-{SYSTEM}'
    release = pin['zig'].get(target) or sys.exit(f'Pinned Ghostty toolchain does not support {target}')
    ARTIFACTS.mkdir(parents=True, exist_ok=True)
    output = ARTIFACTS / GHOSTTY
    license_file = ARTIFACTS / 'LICENSE.ghostty'
    stamp = ARTIFACTS / f'ghostty-{target}.json'
    if (all(p.is_file() and p.stat().st_size for p in (output, license_file, stamp))
            and stamp.read_bytes() == ghostty_stamp(output, license_file, pin, target).encode()):
        print(f'Ghostty VT {pin["revision"][:12]} is built.')
        return output
    # Never run an old extracted compiler or consume another checkout's zig-out.
    # Keep only the verified archive and published outputs between invocations.
    with tempfile.TemporaryDirectory(dir=ARTIFACTS, prefix='vt-') as directory:
        work = Path(directory)
        source, tools = work / 'src', work / 'zig'
        # A launcher running under a Git hook may inherit the parent repository.
        build_env = ENV.copy()
        for key in ('GIT_DIR', 'GIT_WORK_TREE', 'GIT_INDEX_FILE', 'GIT_COMMON_DIR', 'GIT_OBJECT_DIRECTORY',
                    'GIT_ALTERNATE_OBJECT_DIRECTORIES', 'ZIG_LIB_DIR'):
            build_env.pop(key, None)
        run('git', 'init', '--quiet', source, cwd=work, env=build_env)
        run('git', 'fetch', '--depth=1', '--no-tags', pin['repository'], revision, cwd=source, env=build_env)
        run('git', '-c', 'core.autocrlf=false', 'checkout', '--detach', revision, cwd=source, env=build_env)
        archive = ARTIFACTS / f'zig-{pin["zigVersion"]}-{target}{".zip" if SYSTEM == "windows" else ".tar.xz"}'
        download_pinned(release['url'], archive, release['sha256'], work)
        tools.mkdir()
        # Windows ships bsdtar, which also extracts the verified ZIP archive.
        run('tar', '-xf', archive, '--strip-components=1', '-C', tools)
        zig = tools / ('zig.exe' if SYSTEM == 'windows' else 'zig')
        # Seed the package cache without Codeberg's Git transport. Zig still
        # resolves translate_c's original dependency by its content hash.
        arocc = ARTIFACTS / 'arocc.tar.gz'
        download_pinned(pin['arocc']['url'], arocc, pin['arocc']['sha256'], work, zig_mirrors=False)
        package = source / 'zig-pkg' / pin['arocc']['package']
        package.mkdir(parents=True)
        run('tar', '-xf', arocc, '--strip-components=1', '-C', package)
        # The cached library must run on CPUs other than the build runner's.
        cpu = [f'-Dcpu={release["cpu"]}'] if 'cpu' in release else []
        run(zig, 'build', '-Demit-lib-vt', '-Demit-xcframework=false', '-Doptimize=ReleaseFast', *cpu, cwd=source, env=build_env)
        built = source / 'zig-out' / ('bin' if SYSTEM == 'windows' else 'lib') / GHOSTTY
        # Dereference versioned symlinks before publishing. Commit the stamp last.
        for src, dest in ((built, output), (source / 'LICENSE', license_file)):
            if not src.is_file() or not src.stat().st_size:
                sys.exit(f'Pinned Ghostty build missing or empty: {src}')
            shutil.copy2(src, work / dest.name)
        pending = work / stamp.name
        pending.write_bytes(ghostty_stamp(work / output.name, work / license_file.name, pin, target).encode())
        for dest in (output, license_file, stamp):
            (work / dest.name).replace(dest)
    return output


def stage(ghostty, ghostty_license=None, service_dir=None, *, docs_artifact=None):
    """Lay the bundle out as installers and deployed updaters expect to find it."""
    service_dir = service_dir or SERVICE_DIR
    helper = f'neoism-update-helper{SUFFIX}'
    helper_paths = [service_dir / helper, service_dir / 'web/native' / helper]
    if SYSTEM == 'macos' and service_dir.name == 'MacOS':
        helper_paths.append(service_dir.parent / 'Resources/web/native' / helper)
    helper_source = next((path for path in helper_paths if path.is_file()), None)
    if not helper_source:
        raise FileNotFoundError(f'Missing {helper} for services in {service_dir}')
    if DIST.exists():
        shutil.rmtree(DIST)
    native = DIST / 'web/native'
    native.mkdir(parents=True)
    shutil.copy2(RUNE_TARGET / 'release' / f'neoism-rune{SUFFIX}', DIST / f'neoism{SUFFIX}')
    for name in SERVICES:
        shutil.copy2(service_dir / f'{name}{SUFFIX}', DIST / f'{name}{SUFFIX}')
    shutil.copy2(helper_source, native / helper)
    shutil.copy2(ghostty, DIST / GHOSTTY)
    # Direct staging callers may still supply the old source-checkout layout.
    if ghostty_license is None:
        ghostty_license = ghostty.parent / 'LICENSE.ghostty'
        if not ghostty_license.is_file():
            ghostty_license = ghostty.parent / 'ghostty/LICENSE'
    shutil.copy2(ghostty_license, DIST / 'LICENSE.ghostty')
    for name in ('LICENSE', 'NOTICE'):
        shutil.copy2(ROOT / name, DIST / name)
    (DIST / 'licenses').mkdir()
    for source, name in LICENSES:
        shutil.copy2(ROOT / source, DIST / 'licenses' / name)
    # Deployed updaters refuse a bundle without these. Nothing reads their contents: the app
    # is one native executable, and there is no browser UI.
    (DIST / 'web/app').mkdir()
    (DIST / 'web/app/manifest.json').write_text(json.dumps({'runtime': 'rune', 'entry': None, 'files': {}}) + '\n')
    (DIST / 'web/agent-gui').mkdir()
    for marker in ('web/index.html', 'web/agent-gui/index.html'):
        (DIST / marker).write_bytes(MARKER)
    reuse = ('--artifact', docs_artifact) if docs_artifact else ()
    run('node', ROOT / 'scripts/build-docs.mjs', *reuse, '--out', DIST / 'resources/docs')


def component_files(component):
    if component == 'app':
        return [RUNE_TARGET / 'release' / ('neoism-rune' + SUFFIX), ARTIFACTS / GHOSTTY, ARTIFACTS / 'LICENSE.ghostty']
    if component == 'services':
        files = [SERVICE_DIR / (name + SUFFIX) for name in [*SERVICES, 'neoism-update-helper']]
        if SYSTEM == 'linux':
            files.append(SERVICE_DIR / 'verify_linux_payload')
        return files
    raise ValueError(component)


def transfer(component, *, receive=False):
    """Only move declared build outputs. Never unpack a target directory into a signing job."""
    import tomllib
    folder = ROOT / 'target' / 'handoff' / component
    files = component_files(component)
    source = [folder / path.name for path in files] if receive else files
    if any(p.is_symlink() or not p.is_file() or not p.stat().st_size for p in source):
        raise ValueError(f'Incomplete {component} handoff')
    identity = {
        'version': tomllib.loads((ROOT / 'Cargo.toml').read_text(encoding='utf-8'))['workspace']['package']['version'],
        'commit': subprocess.check_output(['git', 'rev-parse', 'HEAD'], cwd=ROOT, text=True).strip(),
        'platform': SYSTEM, 'arch': ARCH, 'component': component,
        'sha256': {p.name: sha256(p) for p in source},
    }
    manifest = folder / 'manifest.json'
    if receive:
        if json.loads(manifest.read_text(encoding='utf-8')) != identity:
            raise ValueError(f'Mismatched {component} handoff')
        for src, dest in zip(source, files):
            dest.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(src, dest)
            dest.chmod(0o644 if dest.name == 'LICENSE.ghostty' else 0o755)
    else:
        folder.mkdir(parents=True, exist_ok=False)
        for src in files:
            shutil.copyfile(src, folder / src.name)
        manifest.write_text(json.dumps(identity), encoding='utf-8')


def main():
    # `--reuse-services` packages the services already in target/release (a local dry run of
    # the layout); a release always builds and tests them here.
    reuse_services = '--reuse-services' in sys.argv[1:]
    test_app_only = '--test-app-only' in sys.argv[1:]
    install = '--install-linux' in sys.argv[1:]
    if install and (SYSTEM != 'linux' or test_app_only or '--ghostty-only' in sys.argv[1:]):
        sys.exit('--install-linux requires a full Linux bundle')
    if '--ghostty-only' not in sys.argv[1:] and sys.version_info < (3, 11):
        sys.exit('Rune packaging requires Python 3.11 or newer')
    if '--print-ghostty-path' in sys.argv[1:]:
        if '--ghostty-only' not in sys.argv[1:]:
            sys.exit('--print-ghostty-path requires --ghostty-only')
        with contextlib.redirect_stdout(sys.stderr):
            ghostty = build_ghostty()
        print(ghostty)
        return
    if not test_app_only and '--ghostty-only' not in sys.argv[1:]:
        docs = ROOT / 'vendor/neoism-docs'
        for name in ('manifest.json', 'bundle/content.json', 'reference/openapi.json', 'package.json', 'package-lock.json'):
            if not (docs / name).is_file():
                sys.exit(f'Missing pinned docs file {name}; run make docs-init before packaging')
    if '--assemble' in sys.argv:
        transfer('services', receive=True)
        transfer('app', receive=True)
        stage(ARTIFACTS / GHOSTTY, ARTIFACTS / 'LICENSE.ghostty', SERVICE_DIR)
        run(sys.executable, ROOT / 'scripts/package-rune-release.py', '--assembled')
        return
    services_only = '--build-services' in sys.argv
    app_only = '--build-app' in sys.argv
    ghostty = None if services_only else build_ghostty()
    if '--ghostty-only' in sys.argv[1:]:
        print(ghostty)
        return
    if not reuse_services and not test_app_only and not app_only:
        ENV['CARGO_TARGET_DIR'] = str(SERVICE_TARGET)
        # Shell argument forwarding and process ownership on the actual host, before the long builds.
        if SYSTEM != 'windows':
            run('cargo', 'test', '--locked', '--release', '-p', 'teletypewriter', 'macos_exec_tests', '--lib')
            run('cargo', 'test', '--locked', '--release', '-p', 'neoism-terminal-pty', '--test', 'process_lifecycle')
        else:
            # Type-checking on a Mac cannot validate NTFS publication and rollback.
            # Exercise the exact checkout on the native runner before packaging.
            run('cargo', 'run', '--locked', '--release', '--manifest-path',
                ROOT / 'neoism-workspace-daemon/src/project_sync/repro/Cargo.toml')
        run('cargo', 'build', '--locked', '--release', '-p', 'neoism-workspace-daemon', '-p', 'neoism-agent', '-p', 'neoism-update-helper')
        updater = ('cargo', 'test', '--locked', '--release', '-p', 'neoism-update-helper', '--bin', 'neoism-update-helper')
        run(*updater)
        if services_only:
            if SYSTEM == 'linux':
                run('cargo', 'build', '--locked', '--release', '-p', 'neoism-update-helper', '--example', 'verify_linux_payload')
                shutil.copy2(SERVICE_DIR / 'examples/verify_linux_payload', SERVICE_DIR / 'verify_linux_payload')
            transfer('services')
            return
    # The app has its own workspace and toolchain (`rune/app/rust-toolchain.toml`).
    commit = subprocess.check_output(['git', 'rev-parse', '--short', 'HEAD'], cwd=ROOT, text=True).strip()
    # A dry run keeps the developer's own release profile, so it reuses their build.
    rune_env = {**(os.environ if reuse_services else ENV), 'GIT_HASH': commit, 'CARGO_TARGET_DIR': str(RUNE_TARGET)}
    rune_env.pop('RUSTUP_TOOLCHAIN', None)
    rune_env['NEOISM_GHOSTTY_VT'] = str(ghostty)
    # Some app tests temporarily change process-wide configuration and home directories.
    app_tests = ('cargo', 'test', '--locked', '--release', '--', '--test-threads=1')
    if test_app_only:
        run(*app_tests, cwd=RUNE, env=rune_env)
        return
    run('cargo', 'build', '--locked', '--release', cwd=RUNE, env=rune_env)
    if not reuse_services:
        run(*app_tests, cwd=RUNE, env=rune_env)
    if app_only:
        transfer('app')
        return
    override = os.environ.get('NEOISM_SERVICES_DIR') if reuse_services else None
    stage(ghostty, ARTIFACTS / 'LICENSE.ghostty', Path(override).resolve() if override else SERVICE_DIR,
          docs_artifact=os.environ.get('NEOISM_DOCS_ARTIFACT'))
    options = [flag for flag in ('--reuse-services', '--install-linux') if flag in sys.argv[1:]]
    run(sys.executable, ROOT / 'scripts/package-rune-release.py', *options)


if __name__ == '__main__':
    main()
