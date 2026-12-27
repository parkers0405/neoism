#!/usr/bin/env python3
"""Render reference surfaces and exercise editor input without touching live user files."""
from scene_fixture import SceneFixture, nodes

fixture = SceneFixture(__doc__, '/tmp/neoism-rune-verify/headless')

def render(name, scene, events=(), size='1252x674', realtime=False):
    tree = fixture.render(name, scene, events, size=size, scale=2, realtime=realtime)
    names = [n['name'] for n in nodes(tree.get('accessibility', tree)) if isinstance(n.get('name'), str)]
    print(f'PASS render {name}')
    return '\n'.join(names)

for scene in ['welcome', 'chat', 'themes', 'backgrounds', 'settings', 'editor-markdown', 'split-management']:
    render(scene, scene)

def key(t, name):
    return {'t': t, 'type': 'key', 'name': name}

def type_text(t, text):
    return {'t': t, 'type': 'type', 'text': text}

render('completion-narrow', 'lsp-complete', size='260x420')
render('welcome-narrow', 'welcome', size='260x420')
render('agent-narrow', 'chat', size='260x420')
text = render('rebind-conflict', 'desktop-keybindings', [{'t': .3, 'type': 'click', 'key': 'keybind:opencommandpalette'}, {'t': .5, 'type': 'key', 'name': 's', 'alt': True}])
assert 'Already used by Search files' in text, 'Rebinding must preserve fixed shortcuts'
text = render('rebind-palette', 'desktop-keybindings', [{'t': .3, 'type': 'click', 'key': 'keybind:opencommandpalette'}, {'t': .5, 'type': 'key', 'name': 'o', 'ctrl': True, 'cmd': True, 'shift': True}, {'t': .8, 'type': 'click', 'key': 'settings-close'}, {'t': 1, 'type': 'key', 'name': 'o', 'ctrl': True, 'cmd': True, 'shift': True}])
assert 'workspace: Search Files' in text and 'neoism: Backgrounds' in text, 'A captured shortcut must immediately open the command palette'
text = render('database-schema', 'desktop-database', [{'t': .3, 'type': 'click', 'key': 'database-schema-toggle'}])
assert 'PRIMARY KEY' in text and 'tasks_title' in text and 'DEFAULT 0' in text, 'Schema must expose constraints, defaults and indexes'
text = render('database-insert-defaults', 'desktop-database', [{'t': .3, 'type': 'click', 'key': 'database-add-row'}])
assert 'DEFAULT' in text and 'Apply (1)' in text, 'New rows must preserve column defaults until explicitly edited'
text = render('dirty-close-cancel', 'desktop-editor', [type_text(.3, 'Iunsaved '), key(.5, 'Escape'), {'t': .7, 'type': 'key', 'name': 'p', 'alt': True}, type_text(.9, 'Close Tab'), key(1.1, 'Enter')])
assert 'Unsaved changes' in text and 'Keep editing' in text, 'Closing a modified buffer must preserve it pending a choice'

chord = lambda t, name, **mods: {'t': t, 'type': 'key', 'name': name, **mods}
text = render('tab-arrow-left', 'desktop-editor', [chord(.3, 'a', alt=True), chord(.6, 'Left', ctrl=True, shift=True)])
assert 'fn main() {' in text, 'Ctrl+Shift+Left must return to the previous editor tab'
text = render('tab-arrow-right', 'desktop-editor', [chord(.3, 'a', alt=True), chord(.6, 'Left', ctrl=True, shift=True), chord(.9, 'Right', ctrl=True, shift=True)])
assert 'fn main() {' not in text, 'Ctrl+Shift+Right must activate the next tab'
text = render('workspace-shortcut-restore', 'desktop-editor', [chord(.3, 'w', ctrl=True, cmd=True, shift=True), chord(.7, '1', alt=True)])
assert 'fn main() {' in text, 'Alt+1 must restore the first workspace after Ctrl+Shift+W'
text = render('workspace-plus-new', 'desktop-editor', [{'t': .3, 'type': 'click', 'key': 'workspace-new'}])
assert 'fn main() {' not in text, 'Workspace plus must open a new workspace with its own content'
text = render('workspace-plus-restore', 'desktop-editor', [{'t': .3, 'type': 'click', 'key': 'workspace-new'}, chord(.7, '1', alt=True)])
assert 'fn main() {' in text, 'Workspace plus must preserve the existing editor workspace'

text = render('palette-q-tab', 'desktop-editor', [chord(.3, 'a', alt=True), chord(.5, 'p', alt=True), type_text(.7, 'q'), key(.9, 'Enter')])
assert 'fn main() {' in text, 'Exact palette q closes only the Agent tab'
text = render('palette-qall-adjacent', 'desktop-editor', [chord(.3, 'w', ctrl=True, cmd=True, shift=True), chord(.5, 'p', alt=True), type_text(.7, 'qall'), key(.9, 'Enter')])
assert 'fn main() {' in text, 'Exact palette qall restores the neighboring workspace'
print('All headless checks passed.')
