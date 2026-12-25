#!/usr/bin/env python3
"""Plays through /recover in the real game, slowly enough to watch, and checks each step."""
import json, os, pathlib, re, shutil, subprocess, sys, time
HERE = pathlib.Path(__file__).resolve().parent
CTL, SOCK = str(HERE/'bin/horizon-ctl'), str(HERE/'control.sock')
SAVES = HERE/'game/saves'
PACE = float(os.environ.get('PACE', '1'))
A, B = (0, 101, 4), (2, 101, 4)
passed = 0

def ctl(*a, ok=True):
    r = subprocess.run([CTL, '--socket', SOCK, '--timeout', '120', *map(str, a)], capture_output=True, text=True)
    if ok and r.returncode: fail(f"{' '.join(map(str, a))[:80]}: {(r.stdout + r.stderr).strip()[:300]}")
    try: return json.loads(r.stdout)
    except ValueError: return {}
def cmd(line): return '\n'.join(ctl('command', line).get('chat') or [])
def wait(s): time.sleep(s*PACE)
def show(text, color='yellow'): cmd('title @a actionbar ' + json.dumps({'text': text, 'color': color, 'bold': True}))
def step(text): print(f'\n== {text}', flush=True); show(text); wait(2.5)
def check(what, good, detail=''):
    global passed
    if not good: fail(f'{what} {detail}')
    passed += 1; print(f'   PASS {what}', flush=True)
    cmd('tellraw @a ' + json.dumps([{'text': 'PASS ', 'color': 'green', 'bold': True}, {'text': what, 'color': 'white', 'bold': False}])); wait(1.5)
def fail(why):
    print('   FAIL', why, flush=True)
    subprocess.run([CTL, '--socket', SOCK, 'command', 'title @a actionbar ' + json.dumps({'text': 'FAILED: ' + why[:80], 'color': 'red'})], capture_output=True)
    sys.exit(1)
def xdo(*a): subprocess.run([str(HERE/'bin/xdotool'), *map(str, a)], check=True, env={**os.environ, 'LD_LIBRARY_PATH': str(HERE/'lib')})
def say(line):
    xdo('type', '--delay', int(55*PACE), '--', line); xdo('key', 'Return'); wait(1.2)
def use(at):
    ctl('interact', *at); wait(2.5)
    xdo('search', '--name', 'Horizon', 'windowfocus'); xdo('mousemove', 280, 300, 'click', 1); wait(.5)
def close(): wait(1); xdo('mousemove', 702, 54, 'click', 1); wait(1)
def items(): return ctl('inventory')['counts'].get('finality_example_computer:computer', 0)
def place(at):
    ctl('select', 'finality_example_computer:computer'); ctl('place', *at); wait(1)
def hold_one(why):
    for _ in range(20):
        if items() == 1: return check(why, True)
        time.sleep(.25)
    fail(f'{why}: {items()} in the inventory')
def saved(name, text):
    """Whether some disk of the world holds this file with this text."""
    for _ in range(20):
        for f in SAVES.glob('Recover Demo/finality-volumes/*.fvfs'):
            data = f.read_bytes()
            if name.encode() in data and data.split(name.encode())[1][4:4+len(text)] == text.encode(): return True
        time.sleep(.25)
    return False
def disk_id(listing, name):
    m = re.search(r'^([0-9a-f]{12}): .*\b' + re.escape(name), listing, re.M)
    return m.group(1) if m else fail(f'{name} is not listed: {listing}')

shutil.rmtree(SAVES/'Recover Demo', ignore_errors=True)
ctl('launch', '--game', HERE/'bin/horizon-client', '--world', 'Recover Demo', '--creative', '--wait', '--test-terrain',
    '--resources', HERE/'resources', '--game-dir', HERE/'game', '--home', HERE/'home')
time.sleep(2)
for c in ('gamerule minecraft:advance_time false', 'time set noon', 'fill -9 100 -9 11 100 13 smooth_stone', 'fill -9 101 -9 11 108 13 air',
          'tp @s 1.5 101 1.5', 'clear @s', 'gamemode survival', 'effect give @s minecraft:resistance infinite 4 true'): cmd(c)
wait(3); ctl('look-at', 'block', *A, ok=False)

step('1. Place a computer and save a file on it')
cmd('give @s finality_example_computer:computer'); wait(1); place(A); use(A)
say('echo my homework > homework.txt'); say('cat homework.txt'); close()
check('the file is on its disk', saved('/homework.txt', 'my homework'))

step('2. Wipe the block with /setblock: nothing drops')
cmd('setblock %d %d %d air' % A); wait(2)
check('no item is left', items() == 0)

step('3. /recover finds the lost disk')
found = cmd('recover'); lost = disk_id(found, 'homework.txt'); wait(4)
check('listed as: computer gone from 0 101 4', 'computer gone from 0 101 4 in overworld' in found, found)

step(f'4. /recover {lost} gives it back')
check('the disk itself was recovered', cmd(f'recover {lost}') == f'Recovered disk {lost}')
hold_one('a computer is in the inventory')
place(B); use(B); say('cat homework.txt'); say('cp homework.txt restored.txt'); close()
check('the file is intact on the new computer', saved('/restored.txt', 'my homework'))

step('5. A disk that is in use is refused')
said = cmd(f'recover {lost}'); wait(1.5)
check('refused, and told where it is', said == 'That disk is in use at 2 101 4 in overworld', said)

step('6. Another computer: break it and burn the item in lava')
cmd('give @s finality_example_computer:computer'); wait(1); place(A); use(A); say('echo hot stuff > burnt.txt'); close()
check('the file is on its disk', saved('/burnt.txt', 'hot stuff'))
cmd('setblock %d %d %d air destroy' % A); wait(1); cmd('setblock %d %d %d lava' % A); wait(4)
cmd('setblock %d %d %d air' % A); cmd('fill -4 101 1 4 101 8 air replace lava'); wait(1.5)
check('the item is gone', items() == 0 and 'No entity' in cmd('kill @e[type=item]'))

step('7. Its disk is still there: /recover gives a copy')
listing = cmd('recover'); burnt = disk_id(listing, 'burnt.txt'); wait(4)
said = cmd(f'recover {burnt}')
check('a copy, as the item might still exist', said.startswith(f'Recovered a copy of disk {burnt} as '), said)
hold_one('a computer is in the inventory')
place(A); use(A); say('cat burnt.txt'); say('cp burnt.txt rescued.txt'); close()
check('the burnt file is back', saved('/rescued.txt', 'hot stuff'))

step('8. Delete what is left of the burnt one: first it only asks')
said = cmd(f'recover delete {burnt}')
check('it says what would go', 'burnt.txt' in said and f'/recover delete {burnt} confirm' in said and burnt in cmd('recover'), said)
said = cmd(f'recover delete {burnt} confirm')
check('deleted, and no longer listed', said == f'Deleted disk {burnt}' and burnt not in cmd('recover'), said)
said = cmd(f'recover delete {lost} confirm')
check('a disk in use cannot be deleted', said.startswith('That disk is in use at 2 101 4'), said)

print(f'\nALL {passed} CHECKS PASSED', flush=True)
cmd('title @a subtitle ' + json.dumps({'text': f'{passed} checks', 'color': 'white'})); cmd('title @a title ' + json.dumps({'text': 'ALL PASSED', 'color': 'green'}))
time.sleep(12)
if '--stay' not in sys.argv: ctl('quit', ok=False)
