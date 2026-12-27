#!/usr/bin/env python3
"""Package and smoke-test the staged Neoism bundle (`build-rune-release.py`) on this platform:
the archive, the macOS app and disk image, the checksums, and every command the installers
and deployed updaters will run against it."""
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import platform
import plistlib
import shutil
import subprocess
import sys
import tarfile
import tempfile
import tomllib
import zipfile

ROOT = Path(__file__).resolve().parent.parent
DIST = Path(os.environ.get('NEOISM_RELEASE_DIST') or ROOT / 'target/rune-dist').resolve()
VERSION = tomllib.loads((ROOT / 'Cargo.toml').read_text())['workspace']['package']['version']
SYSTEM = {'Linux': 'linux', 'Darwin': 'darwin', 'Windows': 'windows'}[platform.system()]
ARCH = 'aarch64' if platform.machine().lower() in ('arm64', 'aarch64') else 'x86_64'
SUFFIX = '.exe' if SYSTEM == 'windows' else ''
LIBRARIES = {'linux': ['libghostty-vt.so'], 'darwin': ['libghostty-vt.dylib'], 'windows': ['ghostty-vt.dll']}[SYSTEM]
OUT = Path(os.environ.get('NEOISM_RELEASE_OUT') or ROOT / 'release').resolve()
NAME = f'neoism-{SYSTEM}-{ARCH}'

def verify_windows_payload(bundle):
    spec = importlib.util.spec_from_file_location('windows_bundle', ROOT / 'scripts/windows-bundle.py')
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    target = Path(os.environ.get('CARGO_TARGET_DIR') or ROOT / 'target').resolve()
    return module.verify_windows_bundle(bundle, target / 'release')

def run(*args):
    try:
        return subprocess.check_output([str(arg) for arg in args], text=True, stderr=subprocess.STDOUT).strip()
    except subprocess.CalledProcessError as error:
        if error.output:
            print(error.output, file=sys.stderr, end='' if error.output.endswith('\n') else '\n')
        raise

# macOS signing. Without an identity the bundle is ad-hoc signed, as local builds always were.
# NEOISM_CODESIGN_IDENTITY names a Developer ID Application certificate in the keychain;
# NEOISM_NOTARY_PROFILE names `notarytool store-credentials` credentials (in
# NEOISM_NOTARY_KEYCHAIN when they are not in the login keychain).
IDENTITY = os.environ.get('NEOISM_CODESIGN_IDENTITY') or '-'
NOTARY_PROFILE = os.environ.get('NEOISM_NOTARY_PROFILE')
MACH_O = {b'\xcf\xfa\xed\xfe', b'\xce\xfa\xed\xfe', b'\xca\xfe\xba\xbe', b'\xca\xfe\xba\xbf'}

def sign(path):
    # Notarization requires the hardened runtime and a secure timestamp on every executable.
    release = [] if IDENTITY == '-' else ['--options', 'runtime', '--timestamp']
    run('codesign', '--force', '--sign', IDENTITY, *release, path)

def sign_executables(root):
    for path in sorted(root.rglob('*')):
        if path.is_file() and not path.is_symlink() and path.open('rb').read(4) in MACH_O:
            sign(path)

def notarize(path):
    keychain = os.environ.get('NEOISM_NOTARY_KEYCHAIN')
    auth = ['--keychain-profile', NOTARY_PROFILE, *(['--keychain', keychain] if keychain else [])]
    result = json.loads(subprocess.run(['xcrun', 'notarytool', 'submit', str(path), *auth, '--wait',
        '--output-format', 'json'], text=True, stdout=subprocess.PIPE, check=True).stdout)
    if result.get('status') != 'Accepted':
        log = subprocess.run(['xcrun', 'notarytool', 'log', result['id'], *auth], text=True, stdout=subprocess.PIPE).stdout
        sys.exit(f"Apple rejected {path.name} for notarization ({result.get('status')}):\n{log}")

with tempfile.TemporaryDirectory(prefix='neoism-package-') as temporary:
    stage = Path(temporary)
    bundle = stage / NAME
    bundle.mkdir()
    for name in ['neoism' + SUFFIX, 'neoism-workspace-daemon' + SUFFIX,
                 'neoism-agent' + SUFFIX, 'neoism-agent-lua-runner' + SUFFIX, *LIBRARIES, 'LICENSE.ghostty', 'LICENSE', 'NOTICE']:
        shutil.copy2(DIST / name, bundle / name)
    run('node', ROOT / 'scripts/build-docs.mjs', '--verify', DIST / 'resources/docs', '--source', ROOT / 'vendor/neoism-docs')
    for name in ['licenses', 'web/app', 'resources/docs']:
        shutil.copytree(DIST / name, bundle / name)
    # The app is one native executable: the manifest only tells deployed updaters, which
    # require it, that there is nothing else to verify.
    manifest = json.loads((bundle / 'web/app/manifest.json').read_text())
    assert manifest['runtime'] == 'rune' and manifest['files'] == {}
    assert [path.name for path in (bundle / 'web/app').iterdir()] == ['manifest.json']
    runtime = bundle / 'web/native'
    runtime.mkdir()
    helper = 'neoism-update-helper' + SUFFIX
    shutil.copy2(DIST / 'web/native' / helper, runtime / helper)
    for name in LIBRARIES:
        shutil.copy2(bundle / name, runtime / name)
    shutil.copytree(bundle / 'licenses', runtime / 'licenses')
    for name in ['LICENSE', 'NOTICE', 'LICENSE.ghostty']:
        shutil.copy2(bundle / name, runtime / name)
    # Immutable old Linux updaters require BOTH HTML paths and copy the whole tree.
    # Only native trees were copied above: never preserve an old browser GUI.
    (bundle / 'web/agent-gui').mkdir()
    for marker in ['web/index.html', 'web/agent-gui/index.html']:
        if (DIST / marker).read_bytes() != b'<!-- Neoism native runtime resources; no browser UI. -->\n':
            sys.exit(f'Unexpected native updater marker: {marker}')
        shutil.copy2(DIST / marker, bundle / marker)
    service_hashes = verify_windows_payload(bundle) if SYSTEM == 'windows' else {}
    if '--check-staging' in sys.argv[1:]:
        print(f'Checked unsigned {NAME} payload without executing native binaries')
        sys.exit(0)
    OUT.mkdir(exist_ok=True)
    run(bundle / ('neoism' + SUFFIX), '--neoism-verify-runtime')
    for name in ('neoism', 'neoism-workspace-daemon', 'neoism-agent', 'neoism-agent-lua-runner', 'neoism-update-helper'):
        binary = (runtime if name == 'neoism-update-helper' else bundle) / (name + SUFFIX)
        actual = run(binary, '--version')
        if actual != f'{name} {VERSION}':
            sys.exit(f'Expected {name} {VERSION}, got {actual!r}; refusing a mixed-version bundle')
    if SYSTEM == 'linux' and '--reuse-services' not in sys.argv[1:]:
        command = [ROOT / 'target/release/updater-tests'] if '--assembled' in sys.argv else ['cargo', 'test', '--locked', '--release', '-p', 'neoism-update-helper', '--bin', 'neoism-update-helper']
        result = subprocess.check_output([*command, 'legacy_installer_keeps_native_runtime'], cwd=ROOT / 'neoism-frontend/updater', env={**os.environ, 'NEOISM_TEST_UPDATE_PAYLOAD': str(bundle)}, text=True)
        print(result)
        if 'test result: ok. 1 passed;' not in result:
            sys.exit('Linux installer payload test did not run')
    commit = run('git', 'rev-parse', 'HEAD')
    metadata = json.dumps({'version': VERSION, 'commit': commit,
        'platform': SYSTEM, 'architecture': ARCH, 'services': service_hashes}, indent=2) + '\n'
    (bundle / 'build-info.json').write_text(metadata)
    (OUT / f'{NAME}.build-info.json').write_text(metadata)
    if SYSTEM == 'linux':
        shutil.copy2(ROOT / 'scripts/install-neoism-bundle.sh', bundle / 'install-bundle.sh')
        shutil.copy2(ROOT / 'misc/neoism.desktop', bundle / 'neoism.desktop')
        shutil.copy2(ROOT / 'neoism-frontend/shared/assets/icons/neoism.png', bundle / 'neoism.png')
    elif SYSTEM == 'darwin':
        app = bundle / 'Neoism.app'
        contents = app / 'Contents'
        contents.mkdir(parents=True)
        macos = contents / 'MacOS'
        macos.mkdir()
        for name in ['neoism', 'neoism-workspace-daemon', 'neoism-agent', 'neoism-agent-lua-runner']:
            shutil.copy2(bundle / name, macos / name)
        resources = contents / 'Resources'
        resources.mkdir()
        shutil.copytree(bundle / 'web', resources / 'web')
        shutil.copytree(bundle / 'resources/docs', resources / 'resources/docs')
        shutil.copy2(ROOT / 'misc/macos/neoism.icns', resources / 'neoism.icns')
        plist = (ROOT / 'misc/macos/Info.plist').read_text()
        (contents / 'Info.plist').write_text(plist.replace('{{RELEASE_VERSION}}', VERSION).replace('{{VERSION}}', VERSION.split('-')[0]))
        helper = contents / 'Helpers/Neoism Computer Use.app'
        helper_macos = helper / 'Contents/MacOS'
        helper_macos.mkdir(parents=True)
        shutil.copy2(bundle / 'neoism-workspace-daemon', helper_macos / 'neoism-workspace-daemon')
        (helper / 'Contents/Info.plist').write_bytes(plistlib.dumps({
            'CFBundleIdentifier': 'dev.neoism.Neoism.ComputerUse',
            'CFBundleName': 'Neoism Computer Use',
            'CFBundleDisplayName': 'Neoism Computer Use',
            'CFBundleExecutable': 'neoism-workspace-daemon',
            'CFBundlePackageType': 'APPL',
            'CFBundleVersion': VERSION.split('-')[0],
            'LSUIElement': True,
            'LSMinimumSystemVersion': '11.0',
        }))
        # Nested code first, then the bundle that seals it. The loose copies beside the app
        # ship in the archive, so they carry the same identity.
        sign_executables(bundle)
        sign(helper)
        sign(app)
        run('codesign', '--verify', '--deep', '--strict', app)
        assert VERSION in run(macos / 'neoism', '--version')
        run(macos / 'neoism', '--neoism-verify-runtime')
        if NOTARY_PROFILE:
            assert IDENTITY != '-', 'Notarization needs NEOISM_CODESIGN_IDENTITY'
            # One submission covers the app and the loose executables; the ticket is
            # stapled so a first launch offline still passes Gatekeeper.
            submission = stage / f'{NAME}.zip'
            run('ditto', '-c', '-k', '--keepParent', bundle, submission)
            notarize(submission)
            run('xcrun', 'stapler', 'staple', app)
            run('spctl', '--assess', '--type', 'execute', app)
        dmg_source = stage / 'dmg'
        dmg_source.mkdir()
        shutil.copytree(app, dmg_source / 'Neoism.app')
        os.symlink('/Applications', dmg_source / 'Applications')
        dmg = OUT / f'{NAME}.dmg'
        # Size for logical bytes, not APFS blocks shared by cloned copies on the runner.
        payload_bytes = sum(path.stat().st_size for path in dmg_source.rglob('*')
                            if not path.is_symlink() and path.is_file())
        mib = 1024 * 1024
        image_mib = (payload_bytes + mib - 1) // mib + max(64, payload_bytes // (4 * mib))
        run('hdiutil', 'create', '-volname', 'Neoism', '-srcfolder', dmg_source,
            '-size', f'{image_mib}m', '-ov', '-format', 'UDZO', dmg)
        if IDENTITY != '-':
            run('codesign', '--force', '--sign', IDENTITY, '--timestamp', dmg)
        if NOTARY_PROFILE:
            notarize(dmg)
            run('xcrun', 'stapler', 'staple', dmg)
    archive = OUT / (NAME + ('.zip' if SYSTEM == 'windows' else '.tar.gz'))
    if SYSTEM == 'windows':
        # MSI tooling consumes DIST directly. Never merge into a stale browser tree.
        for child in (DIST / 'web').iterdir():
            if child.name not in ('app', 'native'):
                if child.is_dir() and not child.is_symlink():
                    shutil.rmtree(child)
                else:
                    child.unlink()
        shutil.copytree(bundle / 'web', DIST / 'web', dirs_exist_ok=True)
        (bundle / 'README.txt').write_text('Extract the entire folder, then run neoism.exe. Keep the DLLs, services, web, resources and licenses beside it.\n')
        with zipfile.ZipFile(archive, 'w', zipfile.ZIP_DEFLATED) as output:
            for path in bundle.rglob('*'):
                if path.is_file():
                    output.write(path, path.relative_to(stage))
    else:
        with tarfile.open(archive, 'w:gz') as output:
            payload = bundle
            output.add(payload, arcname=payload.name)
    # Validate the archive, not just the staging directory.
    extracted = stage / 'extracted'
    extracted.mkdir()
    if SYSTEM == 'windows':
        with zipfile.ZipFile(archive) as source:
            source.extractall(extracted)
    else:
        with tarfile.open(archive) as source:
            source.extractall(extracted, filter='data')
    installed = extracted / NAME / 'Neoism.app/Contents/MacOS' if SYSTEM == 'darwin' else extracted / NAME
    if SYSTEM == 'windows':
        verify_windows_payload(installed)
    elif SYSTEM == 'darwin':
        contents = installed.parent
        with (contents / 'Info.plist').open('rb') as source:
            icon = plistlib.load(source)['CFBundleIconFile']
        assert icon == 'neoism', 'The macOS bundle does not point to the shipping Neoism icon'
        assert (contents / 'Resources' / f'{icon}.icns').read_bytes() == (ROOT / 'misc/macos/neoism.icns').read_bytes()
        run('codesign', '--verify', '--deep', '--strict', contents.parent)
    elif SYSTEM == 'linux':
        assert 'Icon=neoism' in (installed / 'neoism.desktop').read_text().splitlines()
        assert (installed / 'neoism.png').read_bytes() == (ROOT / 'neoism-frontend/shared/assets/icons/neoism.png').read_bytes()
    docs = installed.parent / 'Resources/resources/docs' if SYSTEM == 'darwin' else installed / 'resources/docs'
    run('node', ROOT / 'scripts/build-docs.mjs', '--verify', docs)
    assert VERSION in run(installed / ('neoism' + SUFFIX), '--version')
    run(installed / ('neoism' + SUFFIX), '--help')
    run(installed / ('neoism' + SUFFIX), '--neoism-verify-runtime')
    run(installed / ('neoism' + SUFFIX), 'update', '--help')
    run(installed / ('neoism' + SUFFIX), '--update', 'nightly', '--help')
    if SYSTEM == 'linux' and '--install-linux' in sys.argv[1:]:
        prefix = Path(os.environ.get('NEOISM_PREFIX') or Path.home() / '.local')
        run('bash', installed / 'install-bundle.sh', installed, prefix, os.environ.get('NEOISM_BIN_DIR') or prefix / 'bin')
    for artifact in OUT.glob(NAME + '.*'):
        if artifact.suffix == '.sha256':
            continue
        digest = hashlib.file_digest(artifact.open('rb'), 'sha256').hexdigest()
        Path(str(artifact) + '.sha256').write_text(f'{digest}  {artifact.name}\n')
        print(artifact)
