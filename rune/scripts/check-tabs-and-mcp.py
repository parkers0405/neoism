#!/usr/bin/env python3
"""Exercise actual Rune pointer drags, reorder chords, and supplied MCP artwork."""
import subprocess
from scene_fixture import SceneFixture

fixture = SceneFixture(__doc__, '/tmp/neoism-rune-tabs-mcp')

out = fixture.out

def render(name, events=(), size='1700x800', at=2):
    return fixture.indexed(name, 'chat-tab-reorder', events, size=size, at=at)

def slots(tree, prefix):
    return sorted((n for k,n in tree.items() if k.startswith(prefix)), key=lambda n:n['bounds'][0])
def workspaces(tree):
    return [n['name'] for n in slots(tree,'workspace-tab:')]

def order(tree):
    return [n['key'] for n in slots(tree,'pane-tab:')]

def drag(source, target, leave=False):
    x,y,w,h=source['bounds']; tx,_,tw,_=target['bounds']; sx=x+w/2; sy=y+h/2
    # The history rail is outside both the tab strip and the split zones.
    dx,dy=(100,sy+100) if leave else (tx+tw*.85,sy)
    # Leave the tab so its marquee returns to a plain accessible title.
    return [{'t':.3,'type':'down','x':sx,'y':sy}, {'t':.6,'type':'move','x':dx,'y':dy},
            {'t':1,'type':'up','x':dx,'y':dy}, {'t':1.2,'type':'move','x':5,'y':5}]
def key(t,name,**mods):return {'t':t,'type':'key','name':name,**mods}

idle=render('tabs-idle')
panes=slots(idle,'pane-tab:')
initial=order(idle)
assert initial==[f'pane-tab:{i}' for i in range(1,6)]
assert 'timeline:mobile-preview' in idle
x,y,w,h=panes[0]['bounds']
closed=render('inactive-close',[{'t':.3,'type':'move','x':x+w/2,'y':y+h/2},{'t':.6,'type':'click','key':'pane-close:1'}])
assert 'timeline:mobile-preview' in closed and order(closed)==initial[1:], 'Closing an inactive tab must preserve the active content'
moved=render('buffer-drag',drag(panes[0],panes[-1]))
assert order(moved)==initial[1:]+initial[:1], 'Pointer drag must reorder buffer tabs'
assert 'agent-wordmark:1-hit-0' in moved, 'Pressing a tab to drag must activate it'
left=render('buffer-key-left',[key(.3,'Left',shift=True,alt=True)])
assert order(left)==initial[:-2]+initial[-2:][::-1]
right=render('buffer-key-right',[key(.3,'Left',shift=True,alt=True),key(.6,'Right',shift=True,alt=True)])
assert order(right)==initial
cancel=render('buffer-outside-drop',drag(panes[0],panes[-1],leave=True))
assert order(cancel)==initial and not any(k.startswith('pane:') for k in cancel)
# Add a third workspace from the second project, then return to the first.
# This distinguishes moving one step by key from dragging across both peers.
three=[key(.2,'2',alt=True),key(.5,'w',alt=True),key(.8,'1',alt=True)]
ready=render('workspace-start',three)
projects=slots(ready,'workspace-tab:')
assert len(projects)==3 and 'timeline:mobile-preview' in ready
first,second,third=workspaces(ready)
assert first!=second and first!=third
cross=drag(projects[0],projects[-1])
moved=render('workspace-drag',three+[dict(e,t=e['t']+1) for e in cross],at=3)
assert workspaces(moved)==[second,third,first], workspaces(moved)
assert slots(moved,'workspace-tab:')[0]['key']=='workspace-tab:preview-second'
assert 'timeline:mobile-preview' in moved, 'Workspace reorder must retain its active content'
expected=[second,first,third]
keyboard=render('workspace-key',three+[key(1.3,'Right',ctrl=True,shift=True,alt=True)],at=3)
assert workspaces(keyboard)==expected
# Alt+Up walks through buffer and workspace focus. Shift+Alt then targets that strip.
keyboard=render('workspace-focused-key',three+[key(1.3,'Up',alt=True),key(1.6,'Up',alt=True),key(1.9,'Right',shift=True,alt=True)],at=3)
assert workspaces(keyboard)==expected

def revealed(tree, prefix, index):
    strip='workspace-tabs' if prefix=='workspace-tab:' else 'pane-tab-strip:'
    left,_,width,_=slots(tree,strip)[0]['bounds']
    x,_,w,_=slots(tree,prefix)[index]['bounds']
    return left-1<=x and x+w<=left+width+1

narrow='1252x674'
overflow=render('tab-overflow',size=narrow)
assert revealed(overflow,'pane-tab:',-1) and not revealed(overflow,'pane-tab:',0)
first=render('buffer-overflow-wrap',[key(.5,'Right',ctrl=True,shift=True)],size=narrow)
assert revealed(first,'pane-tab:',0) and 'agent-wordmark:1-hit-0' in first
# Add seven workspaces via the keyboard, then scroll back to the first one.
setup=[key(.3+i*.2,'w',alt=True) for i in range(7)]+[key(1.7,'1',alt=True)]
before=render('workspace-overflow-start',setup,size=narrow,at=3)
assert len(workspaces(before))==9 and not revealed(before,'workspace-tab:',8)
shifted=render('workspace-overflow',setup+[key(2.2,'9',alt=True)],size=narrow,at=3)
assert revealed(shifted,'workspace-tab:',8) and 'timeline:mobile-preview' not in shifted
print('PASS pointer reorder, outside drop, keyboard reorder, overflow reveal and workspace identity',flush=True)

picker=fixture.indexed('mcp-picker','mcp-icons',scale=1)
actions=fixture.indexed('mcp-actions','mcp-icons',[key(.4,'Enter')],scale=1)
timeline=fixture.indexed('mcp-timeline','mcp-timeline',[{'t':.4,'type':'click','key':'work-line'}],scale=1)
assert len([k for k in picker if k.startswith('picker-row-icon:')])==5
assert 'mcp-header-icon' in actions
assert 'msg:custom-mcp-call' in timeline and 'tool-symbol' in timeline
# Verify custom server pixels, not just an empty image slot or a brand fallback.
for name,tree,keyname in [('mcp-picker',picker,'picker-row-icon:0'),('mcp-actions',actions,'mcp-header-icon'),('mcp-timeline',timeline,'tool-symbol')]:
    x,y,w,h=map(round,tree[keyname]['bounds'])
    path=out/f'{name}.png'
    try:
        from PIL import Image
    except ImportError:
        pixels=subprocess.check_output(['ffmpeg','-v','error','-i',str(path),'-vf',f'format=rgb24,crop={w}:{h}:{x}:{y}','-f','rawvideo','-'])
        colors=list(zip(*[iter(pixels)]*3))
    else:
        with Image.open(path) as image:
            colors=list(image.crop((x,y,x+w,y+h)).convert('RGB').getdata())
    assert any(g>150 and b>100 and r<80 for r,g,b in colors), f'{name}: missing supplied teal pixels'
    assert any(r>180 and g<130 and b<100 for r,g,b in colors), f'{name}: missing supplied orange pixels'
print('PASS supplied MCP artwork in picker, actions header and timeline',flush=True)
