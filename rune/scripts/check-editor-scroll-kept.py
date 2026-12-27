#!/usr/bin/env python3
"""Check that a chat-first file keeps its viewport across a trip to a chat tab."""
from scene_fixture import SceneFixture

fixture = SceneFixture(__doc__, '/tmp/neoism-rune-scroll-kept', motion=True, fps=120)
fixture.env.pop('NEOISM_WORKSPACE_UI', None)
fixture.env['NEOISM_CHAT_FIRST'] = '1'


def run(name, at, events=()):
    return fixture.keyed(name, 'editor-scroll', events, at=at)


def top_row(tree):
    # code-rows moves with the document; the editor itself is the fixed clip.
    _, y, _, height = next(n['bounds'] for n in tree if n['key'].startswith('editor:'))
    return min(int(n['key'].split(':')[1]) for n in tree
               if n['key'].startswith('visual:') and y - 1 <= n['bounds'][1] < y + height)


idle = run('idle', .3)
tabs = [n for n in idle if n['key'].startswith('pane-tab:')]
editor = next(n['key'] for n in tabs if n['name'].endswith('scroll.rs'))
chat = next(n['key'] for n in tabs if n['name'] == 'Review the release notes')
wheel = [{'t': .4 + i * .05, 'type': 'wheel', 'x': 700, 'y': 380, 'dy': -180} for i in range(5)]
before = top_row(run('scrolled', 3, wheel))
assert before > top_row(idle) + 10, ('the file must scroll', before)
away = wheel + [{'t': 1.7, 'type': 'click', 'key': chat}]
assert not any(n['key'].startswith('editor:') for n in run('away', 2, away)), 'File still visible'
back = away + [{'t': 2.3, 'type': 'click', 'key': editor}]
after = top_row(run('returned', 3.2, back))
assert abs(after - before) <= 1, f'back on the file at row {after}, left it at row {before}'
print(f'PASS the file is back at row {after}, where it was left (row {before})')
