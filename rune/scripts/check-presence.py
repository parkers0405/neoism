#!/usr/bin/env python3
"""Verify titlebar, file row and editor presence with six remote peers."""
from scene_fixture import SceneFixture, nodes

fixture = SceneFixture(__doc__, '/tmp/neoism-rune-presence', motion=True, fps=120)

found = fixture.keyed('presence', 'desktop-presence-group', at=.6)

def keyed(prefix): return [n for n in found if n['key'].startswith(prefix)]
avatars=sorted(keyed('titlebar-presence:'),key=lambda n:n['bounds'][0])
assert len(avatars)==4 and '@scene' not in avatars[0]['key'], 'local user leads the titlebar'
assert all(b['bounds'][0]>a['bounds'][0] for a,b in zip(avatars,avatars[1:]))
hover = fixture.render('hover', 'desktop-presence-group', [{'t': .2, 'type': 'move', 'key': avatars[-1]['key']}], at=.6)
labels = [node.get('name') for node in nodes(hover['accessibility'])]
assert '+3' in labels and '+2' in labels, 'titlebar and tree overflow counts'
assert labels.count('Cy') >= 2, 'hover displays the peer name in addition to the avatar label'
rows=keyed('tree-presence'); assert len(rows)==2,'two files have people in them'
tree={n['key']:n['bounds'] for n in keyed('tree:')}
for cluster in rows:
    row=next(b for b in tree.values() if b[1]-1<=cluster['bounds'][1]<=b[1]+b[3])
    assert cluster['bounds'][0]+cluster['bounds'][2]<=row[0]+row[2]+1 and cluster['bounds'][0]>row[0]+row[2]/2,'right end of the row'
carets=keyed('peer-caret:'); flags=keyed('peer-flag:')
assert len(carets)==5 and len(flags)==5,([n['key'] for n in carets],[n['key'] for n in flags])
for caret in carets:
    flag=next(f for f in flags if f['key'].split(':')[1]==caret['key'].split(':')[1])
    assert abs(flag['bounds'][0]-caret['bounds'][0])<1 and flag['bounds'][1]<=caret['bounds'][1],('the flag sits over its caret',caret,flag)
beam=next(n for n in carets if n['key']=='peer-caret:Bob')['bounds']; block=next(n for n in carets if n['key']=='peer-caret:Cy')['bounds']
assert beam[2]<=2.01 and block[2]>beam[2]*3,'insert is a beam, normal a block'
bands=keyed('peer-selection:Ada'); assert len(bands)==2 and bands[0]['bounds'][1]!=bands[1]['bounds'][1],'a selection bands each line it crosses'
print('PASS titlebar, tree rows, carets, flags and selections for six staged people')
