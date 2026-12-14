#!/usr/bin/env python3
import argparse, json, os, socket, subprocess, sys, tempfile, time, signal, traceback
from pathlib import Path

REPO = Path(__file__).resolve().parents[1]
OUT = REPO / 'build' / 'de-emu-e2e'
CTL = ('127.0.0.1', 0)
EMU = ('127.0.0.1', 0)
results = []
req_id = 0

def record(name, ok=True, detail=None):
    row = {'name': name, 'ok': bool(ok), 'detail': detail}
    results.append(row)
    print(('PASS' if ok else 'FAIL'), name, detail if detail is not None else '', flush=True)

def connect(addr, timeout=6):
    s = socket.create_connection(addr, timeout=timeout)
    s.settimeout(timeout)
    return s

def ctl(command):
    global req_id
    req_id += 1
    msg = {'id': req_id, 'cmd': command[0]}
    msg.update(command[1] if len(command) > 1 else {})
    with connect(CTL) as s:
        s.sendall((json.dumps(msg, separators=(',', ':')) + '\n').encode())
        f = s.makefile('rb')
        line = f.readline()
    if not line:
        raise RuntimeError('empty ctl response')
    resp = json.loads(line)
    if not resp.get('ok'):
        raise RuntimeError(f"ctl {msg} failed: {resp}")
    return resp.get('data')

def state():
    return ctl(('get_state',))

def frame(name):
    with connect(EMU, timeout=4) as s:
        s.sendall(b'FRAME\n')
        f = s.makefile('rb')
        header = f.readline().decode().strip().split()
        if len(header) != 5 or header[0] != 'FRAME':
            raise RuntimeError(f'bad frame header: {header}')
        seq, w, h, n = map(int, header[1:])
        data = bytearray()
        while len(data) < n:
            chunk = f.read(n - len(data))
            if not chunk:
                raise RuntimeError('short frame')
            data.extend(chunk)
    path = OUT / f'{len(results):02d}-{name}.png'
    path.write_bytes(bytes(data))
    return {'path': str(path), 'seq': seq, 'size': [w, h]}

def wait_state(pred, timeout=5, what='state'):
    deadline = time.time() + timeout
    last = None
    while time.time() < deadline:
        try:
            last = state()
            if pred(last):
                return last
        except Exception:
            pass
        time.sleep(0.12)
    raise AssertionError(f'timeout waiting for {what}; last={last}')

def touch(phase, x=0, y=0):
    ctl(('inject_touch', {'phase': phase, 'slot': 0, 'x': int(x), 'y': int(y)}))

def tap(x, y, settle=0.18):
    touch('down', x, y)
    time.sleep(0.045)
    touch('up', x, y)
    time.sleep(settle)

def swipe(x1, y1, x2, y2, ms=240, hold_ms=0, steps=12):
    touch('down', x1, y1)
    for i in range(1, steps + 1):
        x = x1 + (x2 - x1) * i / steps
        y = y1 + (y2 - y1) * i / steps
        time.sleep(ms / 1000 / steps)
        touch('move', x, y)
    if hold_ms:
        time.sleep(hold_ms / 1000)
    touch('up', x2, y2)
    time.sleep(0.30)

def key(evdev, settle=0.12):
    ctl(('inject_key', {'keycode': evdev, 'pressed': True}))
    time.sleep(0.035)
    ctl(('inject_key', {'keycode': evdev, 'pressed': False}))
    time.sleep(settle)

def launch(desktop_id):
    ctl(('launch', {'desktop_id': desktop_id}))

def check(name, cond, detail=None):
    if not cond:
        raise AssertionError(f'{name}: {detail}')
    record(name, True, detail)

def free_port():
    with socket.socket() as sock:
        sock.bind(('127.0.0.1', 0))
        return sock.getsockname()[1]

def build_inputs():
    builds = [
        ['cargo', 'build', '--manifest-path', str(REPO / 'tools/rabbiz-de/Cargo.toml'), '-p', 'de-bin', '--features', 'emu'],
        ['cargo', 'build', '--manifest-path', str(REPO / 'tools/rabbiz-apps/Cargo.toml'), '-p', 'rabbiz-notes', '-p', 'rabbiz-calculator'],
        ['cargo', 'build', '--manifest-path', str(REPO / 'tools/rabbiz-osk/Cargo.toml'), '-p', 'osk-wayland'],
    ]
    for cmd in builds:
        print('+', ' '.join(cmd), flush=True)
        subprocess.run(cmd, check=True)

def main():
    global CTL, EMU, OUT
    parser = argparse.ArgumentParser(description='Run the Tier-2 rabbiz-de emulator workflow matrix.')
    parser.add_argument('--no-build', action='store_true', help='use existing target/debug binaries')
    parser.add_argument('--out', type=Path, default=OUT, help='artifact directory')
    args = parser.parse_args()
    OUT = args.out.resolve()
    OUT.mkdir(parents=True, exist_ok=True)
    for old in OUT.glob('*.png'):
        old.unlink()
    ctl_port = free_port()
    emu_port = free_port()
    while emu_port == ctl_port:
        emu_port = free_port()
    CTL = ('127.0.0.1', ctl_port)
    EMU = ('127.0.0.1', emu_port)
    if not args.no_build:
        build_inputs()
    home = Path(tempfile.mkdtemp(prefix='rabbiz-emu-e2e-home-'))
    runtime = Path(tempfile.mkdtemp(prefix='rabbiz-emu-e2e-runtime-'))
    runtime.chmod(0o700)
    env = os.environ.copy()
    env.update({
        'HOME': str(home),
        'XDG_CONFIG_HOME': str(home / '.config'),
        'XDG_DATA_HOME': str(home / '.local' / 'share'),
        'XDG_STATE_HOME': str(home / '.local' / 'state'),
        'XDG_CACHE_HOME': str(home / '.cache'),
        'XDG_RUNTIME_DIR': str(runtime),
        'XDG_DATA_DIRS': f"{REPO / 'rootfs-overlay' / 'usr' / 'share'}:/usr/local/share:/usr/share",
        'PATH': f"{REPO / 'tools/rabbiz-apps/target/debug'}:{REPO / 'tools/rabbiz-osk/target/debug'}:" + env.get('PATH', ''),
        'RABBIZ_MOCK_SYSTEM': '1',
        'RUST_LOG': 'info',
        'DE_GESTURE_DEBUG': '1',
    })
    for p in [home/'.config', home/'.local/share', home/'.local/state', home/'.cache']:
        p.mkdir(parents=True, exist_ok=True)
    log = open(OUT / 'compositor.log', 'wb')
    cmd = [
        'dbus-run-session', '--', 'env', *[f'{k}={v}' for k, v in env.items()],
        str(REPO / 'tools/rabbiz-de/target/debug/rabbiz-de'),
        '--backend=virtual', '--size=720x1600', '--headless',
        f'--ctl-listen={CTL[0]}:{CTL[1]}', f'--emu-listen={EMU[0]}:{EMU[1]}',
    ]
    proc = subprocess.Popen(cmd, stdout=log, stderr=subprocess.STDOUT, start_new_session=True)
    try:
        wait_state(lambda s: True, 8, 'compositor ctl')
        st = state()
        check('boot starts on keyguard', st['locked'] is True, st)
        fr = frame('boot-lock')
        record('capture boot lock frame', True, fr)

        swipe(360, 1500, 360, 700, 240)
        st = wait_state(lambda s: not s['locked'], 4, 'swipe unlock')
        check('swipe unlock leaves keyguard', st['locked'] is False, st)
        check('first run shown before setup completion', st['screen'] == 'firstrun', st)
        fr = frame('first-run')
        record('capture first-run frame', True, fr)

        # Exercise both language hit targets, keep English as the final test locale.
        tap(360, 755)
        tap(360, 858)
        tap(360, 1475, settle=0.5)
        st = wait_state(lambda s: s['screen'] == 'home' and not s['locked'], 5, 'home after first run')
        check('first-run finish reaches home', st['screen'] == 'home', st)
        check('first-run language selection persists', st.get('language') == 'en', st)
        fr = frame('home')
        record('capture home frame', True, fr)

        launch('com.devded.rabbiz.apps.notes')
        st = wait_state(lambda s: any(w['app_id'] == 'com.devded.rabbiz.apps.notes' and w['focused'] for w in s['windows']), 7, 'notes focused')
        check('notes launches and receives focus', True, st)
        fr = frame('notes-list')
        record('capture notes frame', True, fr)

        tap(360, 150, settle=0.7)
        st = wait_state(lambda s: s['insets']['ime_bottom'] > 0, 4, 'osk ime inset')
        check('tapping notes search opens OSK inset', st['insets']['ime_bottom'] > 250, st)
        fr = frame('notes-osk-en')
        record('capture English OSK frame', True, fr)
        tap(42, 1285, settle=0.35)  # q row on the English layout
        fr = frame('notes-osk-en-key')
        record('capture English OSK key commit frame', True, fr)
        tap(680, 1576, settle=0.35)  # bottom-right language key
        fr = frame('notes-osk-th')
        record('capture Thai OSK frame', True, fr)
        tap(42, 1285, settle=0.35)
        fr = frame('notes-osk-th-key')
        record('capture Thai OSK key commit frame', True, fr)

        # Use a deliberate large-rise Home gesture. A medium slow rise is the
        # Recents gesture by design, so relying on injected velocity made this
        # matrix timing-flaky.
        swipe(360, 1580, 360, 300, 220)
        st = wait_state(lambda s: s['foreground'] == 'shell' and s['screen'] == 'home', 4, 'home gesture')
        check('home gesture returns to shell home', True, st)

        launch('com.devded.rabbiz.apps.calculator')
        st = wait_state(lambda s: any(w['app_id'] == 'com.devded.rabbiz.apps.calculator' and w['focused'] for w in s['windows']), 7, 'calculator focused')
        check('calculator launches and receives focus', True, st)
        fr = frame('calculator')
        record('capture calculator frame', True, fr)

        # Immersive mode belongs to foreground apps: both compositor-drawn
        # system bars disappear while the app content remains visible.
        ctl(('set_immersive', {'enabled': True}))
        st = wait_state(lambda s: s['immersive'] is True and s['foreground'] == 'app', 4, 'immersive app')
        check('immersive mode enables for foreground app', True, st)
        fr = frame('immersive-calculator')
        record('capture immersive calculator frame', True, fr)
        ctl(('set_immersive', {'enabled': False}))
        st = wait_state(lambda s: s['immersive'] is False, 4, 'immersive off')
        check('immersive mode disables', True, st)

        # Bottom swipe-and-hold opens Recents with both windows present.
        swipe(360, 1580, 360, 900, 240, hold_ms=600)
        st = wait_state(lambda s: s['foreground'] == 'shell' and s['screen'] == 'recents', 5, 'recents')
        ids = sorted(w['app_id'] for w in st['windows'])
        check('recents shows launched apps', 'com.devded.rabbiz.apps.calculator' in ids and 'com.devded.rabbiz.apps.notes' in ids, st)
        fr = frame('recents')
        record('capture recents frame', True, fr)
        tap(360, 790, settle=0.5)
        st = wait_state(lambda s: s['foreground'] == 'app' and any(w['focused'] for w in s['windows']), 4, 'restore recent app')
        check('tapping recents card restores an app', True, st)
        # Use a deliberate large-rise Home gesture. A medium slow rise is the
        # Recents gesture by design, so relying on injected velocity made this
        # matrix timing-flaky.
        swipe(360, 1580, 360, 300, 220)
        st = wait_state(lambda s: s['foreground'] == 'shell' and s['screen'] == 'home', 4, 'home after recents')
        check('home gesture after recents restore', True, st)

        # Drawer open from Home.
        swipe(360, 1500, 360, 760, 240)
        st = wait_state(lambda s: s['screen'] == 'drawer' and s['foreground'] == 'shell', 4, 'drawer')
        check('swipe up on home opens drawer', True, st)
        fr = frame('drawer')
        record('capture drawer frame', True, fr)
        # Use a deliberate large-rise Home gesture. A medium slow rise is the
        # Recents gesture by design, so relying on injected velocity made this
        # matrix timing-flaky.
        swipe(360, 1580, 360, 300, 220)
        st = wait_state(lambda s: s['screen'] == 'home', 4, 'drawer back home')
        check('home gesture closes drawer', True, st)

        ctl(('set_mock', {'key': 'notif', 'value': 'Messages|สมชาย|เจอกัน 18:00 น.'}))
        st = wait_state(lambda s: s.get('notification_count', 0) >= 1, 4, 'mock notification stored')
        check('mock notification enters shade state', True, st)
        fr = frame('hun-thai')
        record('capture Thai HUN frame', True, fr)
        ctl(('set_panel', {'panel': 'notifications', 'open': True}))
        st = wait_state(lambda s: s.get('panel') == 'notifications', 4, 'notifications panel open')
        check('notifications panel opens', True, st)
        check('mock notification survives shade polling', st.get('notification_count', 0) >= 1, st)
        time.sleep(0.8)
        fr = frame('notifications-panel')
        record('capture notifications panel frame', True, fr)
        ctl(('set_panel', {'panel': 'notifications', 'open': False}))
        st = wait_state(lambda s: s.get('panel') == '', 4, 'notifications panel closed')
        check('notifications panel closes', True, st)

        ctl(('set_panel', {'panel': 'quick', 'open': True}))
        st = wait_state(lambda s: s.get('panel') == 'quick', 4, 'quick panel open')
        check('quick panel opens', True, st)
        time.sleep(0.8)
        fr = frame('quick-panel')
        record('capture quick panel frame', True, fr)
        key(15, settle=0.5)  # Tab: first quick-settings control (evdev contract)
        fr = frame('quick-panel-tab-focus')
        record('capture quick panel keyboard focus frame', True, fr)
        for _ in range(11):
            key(15, settle=0.04)
        key(28, settle=0.8)  # Enter on Desktop tile after 12 focused tiles
        st = wait_state(lambda s: s['desktop_mode'] is True, 5, 'desktop mode via keyboard')
        check('keyboard Tab+Enter activates Desktop quick tile', True, st)
        fr = frame('desktop-mode')
        record('capture desktop mode frame', True, fr)
        ctl(('set_desktop_mode', {'enabled': False}))
        st = wait_state(lambda s: s['desktop_mode'] is False, 4, 'desktop mode off')
        check('desktop mode toggles off', True, st)

        ctl(('set_rotation', {'mode': 'landscape_ccw'}))
        st = wait_state(lambda s: s['orientation'] == 'landscape_ccw' and s['output']['w'] == 1600, 4, 'landscape')
        check('rotation landscape applies to virtual output', True, st)
        fr = frame('landscape')
        record('capture landscape frame', True, fr)
        ctl(('set_rotation', {'mode': 'portrait'}))
        st = wait_state(lambda s: s['orientation'] == 'portrait' and s['output']['w'] == 720, 4, 'portrait')
        check('rotation returns to portrait', True, st)

        ctl(('inject_hw_button', {'button': 'volume_up'}))
        time.sleep(0.4)
        fr = frame('volume-osd')
        record('capture volume OSD frame', True, fr)
        ctl(('inject_hw_button', {'button': 'power'}))
        st = wait_state(lambda s: s['locked'] is True, 4, 'power lock')
        check('power button locks screen', True, st)
        fr = frame('power-lock')
        record('capture power lock frame', True, fr)
        swipe(360, 1500, 360, 700, 240)
        st = wait_state(lambda s: s['locked'] is False, 4, 'unlock after power')
        check('swipe unlock works after power lock', True, st)

        record('emulator workflow matrix', True, {'frames': len(list(OUT.glob('*.png'))), 'artifacts': str(OUT), 'home': str(home)})
        return 0
    except Exception as e:
        try:
            fr = frame('failure')
            record('capture failure frame', True, fr)
        except Exception as fe:
            record('capture failure frame', False, str(fe))
        traceback.print_exc()
        record('emulator workflow matrix', False, str(e))
        return 1
    finally:
        (OUT / 'results.json').write_text(json.dumps(results, ensure_ascii=False, indent=2))
        try:
            os.killpg(proc.pid, signal.SIGTERM)
            proc.wait(timeout=3)
        except Exception:
            try:
                os.killpg(proc.pid, signal.SIGKILL)
            except Exception:
                pass
        log.close()

if __name__ == '__main__':
    sys.exit(main())
