#!/usr/bin/env python3
"""Exercise chat-first editor input through the resulting buffer text."""
from scene_fixture import SceneFixture

fixture = SceneFixture(__doc__, '/tmp/neoism-rune-editor-input')
fixture.env.pop('NEOISM_WORKSPACE_UI', None)
fixture.env['NEOISM_CHAT_FIRST'] = '1'


def key(t, name):
    return {'t': t, 'type': 'key', 'name': name}


def type_text(t, text):
    return {'t': t, 'type': 'type', 'text': text}


def lines(tree):
    return [n['name'] for n in tree if n['key'] == 'text' and n.get('name')]


def point(tree, line, dx):
    x, y, _, h = next(n['bounds'] for n in tree if n['key'] == 'text' and n.get('name') == line)
    return {'x': x + dx, 'y': y + h / 2}


accepted = fixture.keyed('completion-accept', 'lsp-complete', [key(.3, 'Down'), key(.5, 'Enter')])
assert '    items.push' in lines(accepted), 'Completion must replace the prefix'

# Vim Escape also exits insert mode. Plain editing must keep accepting text.
for scene, expected in [('lsp-complete', '    items.p'), ('lsp-complete-plain', '    items.pux')]:
    assert 'lsp-completion' in fixture.indexed(f'open-{scene}', scene, at=.3), scene
    dismissed = fixture.keyed(f'dismiss-{scene}', scene, [key(.3, 'Escape'), type_text(.5, 'x')])
    assert not any(n['key'] == 'lsp-completion' for n in dismissed), 'Escape must close completion'
    assert expected in lines(dismissed), (scene, lines(dismissed))


def editor(name, events=(), **options):
    return fixture.keyed(name, 'editor-input', events, **options)


idle = editor('idle', at=.3)
main = point(idle, 'fn main() {', 42)
second = '    let row_002 = 2;'
for clicks, first in [('double-click', 'fn () {'), ('triple-click', second)]:
    deleted = editor(clicks, [{'t': .3, 'type': clicks, **main}, type_text(.95, 'd')])
    assert lines(deleted)[0] == first, (clicks, lines(deleted)[:3])

split = fixture.keyed('split-idle', 'editor-splits', at=.3)
left = point(split, 'let left_value = 1;', 42)
edited = fixture.keyed('split-click-edit', 'editor-splits', [
    {'t': .3, 'type': 'click', **left}, type_text(.5, 'Ileft_only '), key(1, 'Escape')])
assert 'left_only let left_value = 1;' in lines(edited) and 'let right_value = 2;' in lines(edited), lines(edited)

# The chat-first shell has no VISUAL or line-number chip. Delete the selection
# and check that it reached a line beyond the original viewport.
_, y, _, height = next(n['bounds'] for n in idle if n['key'].startswith('editor:'))
outside = next(n['name'] for n in idle if n['key'] == 'text' and n['bounds'][1] >= y + height)
drag = point(idle, second, 12)
edge = {'x': drag['x'], 'y': y + height + 75}
deleted = editor('drag-edge-scroll', [
    {'t': .3, 'type': 'down', **drag}, {'t': .4, 'type': 'move', **edge},
    {'t': 1.8, 'type': 'up', **edge}, type_text(2, 'd')], realtime=True, at=2.6)
remaining = lines(deleted)
assert remaining[0] == 'fn main() {' and second not in remaining and outside not in remaining, (
    'Drag must delete through the first offscreen row', outside, remaining[:3])

# Click a different line from the jump destination so an ignored click fails.
jump = [type_text(.3, '147G')]
target = '    let row_150 = 150;'
visible = point(editor('jump', jump, at=1.2), target, 90)
assert y < visible['y'] < y + height, visible
clicked = editor('scrolled-click', jump + [{'t': 1.2, 'type': 'click', **visible}, type_text(1.5, 'Ihit ')])
assert '    hit let row_150 = 150;' in lines(clicked), 'Click must hit the visible row after rebasing'

pasted = editor('clipboard-paste', [type_text(.3, 'ggi'),
    {'t': .5, 'type': 'paste', 'text': 'from clipboard\n  exact indent\n'}])
assert lines(pasted)[:3] == ['from clipboard', '  exact indent', 'fn main() {'], lines(pasted)[:3]
print('PASS chat-first editor completion, selection, paste, split focus, edge scroll and rebased click')