"""Offline scene fixture for the Rune regression checks."""
import argparse
import json
import os
from pathlib import Path
import subprocess
import tempfile

from rune_paths import default_binary


def nodes(value):
    if isinstance(value, dict):
        yield value
        value = value.values()
    elif not isinstance(value, list):
        return
    for child in value:
        yield from nodes(child)


class SceneFixture:
    def __init__(self, description, output, *, motion=False, fps=None, trace=False):
        parser = argparse.ArgumentParser(description=description)
        parser.add_argument('--binary', default=default_binary())
        parser.add_argument('--output', default=output)
        args = parser.parse_args()
        self.binary = str(Path(args.binary).resolve())
        self.out = Path(args.output).resolve()
        self.out.mkdir(parents=True, exist_ok=True)
        self.env = {key: os.environ[key] for key in ('PATH', 'SystemRoot', 'WINDIR') if key in os.environ}
        self.env.update(NEOISM_RUNE_OFFLINE='1', NEOISM_RUNE_NO_RESTORE='1', NEOISM_CHAT_FIRST='1')
        registry = self.run(['--list-scenes'])
        self.scenes = frozenset(registry.stdout.splitlines())
        if registry.returncode or not self.scenes:
            raise RuntimeError(f'Cannot load Rune scene registry: {registry.stderr}')
        if motion:
            self.env['NEOISM_REDUCED_MOTION'] = '0'
        self.fps = fps
        self.trace = trace

    def run(self, arguments):
        with tempfile.TemporaryDirectory(prefix='neoism-scene-') as home:
            env = dict(self.env, HOME=home, CFFIXED_USER_HOME=home, USERPROFILE=home,
                       TMPDIR=home, TEMP=home, TMP=home, APPDATA=home, LOCALAPPDATA=home,
                       NEOISM_CONFIG_HOME=home, XDG_CONFIG_HOME=home, XDG_STATE_HOME=home,
                       XDG_CACHE_HOME=home, XDG_DATA_HOME=home, XDG_RUNTIME_DIR=home)
            return subprocess.run([self.binary, *arguments], env=env, cwd=home,
                                  capture_output=True, text=True, timeout=90)

    def render(self, name, scene, events=(), *, at=2, size='1252x674', scale=None,
               realtime=False, input_name=None):
        if scene not in self.scenes:
            raise ValueError(f'Unknown Rune scene: {scene!r} (see --list-scenes)')
        script = self.out / (input_name or f'{name}-input.json')
        script.write_text(json.dumps(events))
        tree = self.out / f'{name}.json'
        cmd = []
        if realtime:
            cmd.append('--realtime')
        cmd.extend(['--scene', scene, '--size', size])
        if scale is not None:
            cmd.extend(['--scale', str(scale)])
        cmd.extend(['--at', str(at)])
        if self.fps is not None:
            cmd.extend(['--fps', str(self.fps)])
        cmd.extend(['--script', str(script), '--snap', str(self.out / f'{name}.png'), '--tree', str(tree)])
        if self.trace:
            cmd.extend(['--trace', str(self.out / f'{name}.jsonl')])
        result = self.run(cmd)
        (self.out / f'{name}.log').write_text(result.stderr)
        if result.returncode:
            raise RuntimeError(f'{name}: {result.stderr}')
        return json.loads(tree.read_text())

    def keyed(self, *args, **kwargs):
        tree = self.render(*args, **kwargs)
        return [n for n in nodes(tree['accessibility']) if 'key' in n]

    def indexed(self, *args, **kwargs):
        return {n['key']: n for n in self.keyed(*args, **kwargs)}