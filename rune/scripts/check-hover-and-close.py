#!/usr/bin/env python3
"""Check chat wordmark geometry, close glyph visibility and editor Space+x."""
from scene_fixture import SceneFixture

fixture = SceneFixture(__doc__, '/tmp/neoism-rune-hover-regressions', motion=True)

render = fixture.indexed


def move_to(t, node):
    x, y, w, h = node['bounds']
    return {'t': t, 'type': 'move', 'x': x + w / 2, 'y': y + h / 2}


def wordmark(scene, setup=()):
    idle = render(f'{scene}-idle', scene, setup, at=3)
    hit_key = next(key for key in idle if key.startswith('agent-wordmark:') and key.endswith('-hit-0'))
    letter_key = hit_key.replace('-hit-0', '-letter-0')
    events = [*setup, move_to(1.4, idle[hit_key])]
    hover = render(f'{scene}-hover', scene, events, at=3)
    before, after = idle[letter_key]['bounds'], hover[letter_key]['bounds']
    assert after[2] > before[2] * 1.12, f'{scene}: hovering must enlarge the letter, beyond idle shimmer'
    assert after[1] < before[1] - before[3] * .12, f'{scene}: hovering must lift the letter'
    leave = render(f'{scene}-leave', scene, [*events, {'t': 2.2, 'type': 'move', 'x': 5, 'y': 5}], at=3)
    assert abs(leave[letter_key]['bounds'][2] - before[2]) < 1.0, 'Letter must ease back after pointer leaves'


def close_buttons():
    # Touch targets persist even when the glyph is hidden. Only the selected
    # content tab has a persistent X; workspace glyphs are hover-only.
    def visible(tree):
        return {k for k,n in tree.items() if k.startswith(('pane-close:', 'workspace-close:')) and n.get('name') == '\uf00d'}

    scene = 'chat-tab-reorder'
    idle = render('tabs-idle', scene)
    selected = {'pane-close:5'}
    assert visible(idle) == selected, visible(idle)
    workspace = next(k for k in idle if k.startswith('workspace-tab:'))
    for key, close in [('pane-tab:3', 'pane-close:3'), ('pane-tab:5', 'pane-close:5'), (workspace, 'workspace-close:0'), ('workspace-tab:preview-second', 'workspace-close:1')]:
        events = [move_to(.4, idle[key])]
        over = render(close.replace(':', '-') + '-hover', scene, events)
        assert visible(over) == selected | {close}, (close, visible(over))
        over_key = next(k for k in over if k.startswith('workspace-tab:')) if key == workspace else key
        assert over[over_key]['bounds'] == idle[key]['bounds'], 'Revealing X must not shift tab geometry'
        assert over[close]['bounds'] == idle[close]['bounds']
        leave = render(close.replace(':', '-') + '-leave', scene, [*events, {'t': 1.2, 'type': 'move', 'x': 5, 'y': 5}])
        assert visible(leave) == selected, visible(leave)


def leader():
    idle = render('editor-idle', 'editor-scroll')
    tabs = {k for k in idle if k.startswith('pane-tab:')}
    editor = next(k for k in tabs if 'scroll.rs' in idle[k]['name'])
    tree = render('space-x-clean', 'editor-scroll', [{'t': .3, 'type': 'type', 'text': ' x'}])
    assert {k for k in tree if k.startswith('pane-tab:')} == tabs - {editor}, 'Space+x must close only the code buffer'
    tree = render('space-x-dirty', 'editor-scroll', [{'t': .3, 'type': 'type', 'text': 'Iunsaved '},
                  {'t': .8, 'type': 'key', 'name': 'Escape'}, {'t': 1, 'type': 'type', 'text': ' x'}])
    assert 'Unsaved changes' in tree['modal']['name'] and editor in tree, 'Space+x must protect unsaved changes'


failures = []
# Welcome and new chats share the agent wordmark. Open one in the left
# split, then focus Automations on the right before hovering the left.
checks = [('Welcome hover', lambda: wordmark('welcome')),
          ('Unfocused new chat hover', lambda: wordmark('split-management', [
              {'t': .3, 'type': 'click', 'key': 'pane-new:1'},
              {'t': .8, 'type': 'click', 'key': 'pane-tab:7'}])),
          ('Close glyphs', close_buttons), ('Space+x', leader)]
for label, check in checks:
    try:
        check()
        print('PASS', label, flush=True)
    except (AssertionError, RuntimeError, StopIteration) as error:
        failures.append(label)
        print('FAIL', label, str(error), flush=True)
if failures:
    raise SystemExit('Failed: ' + ', '.join(failures))
