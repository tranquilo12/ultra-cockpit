"""Exercise the release CLI with private sockets and a temporary home."""
import contextlib
import fcntl
import json
import math
import os
from pathlib import Path
import pty
import select
import signal
import socket
import struct
import subprocess
import sys
import tempfile
import termios
import time

ROOT = Path(__file__).resolve().parents[2]
BIN = ROOT / 'target/release/ultra'
SNAP = json.loads(Path(__file__).with_name("active.json").read_text())
END = b'\x1b[?25l'


def size(fd, w=120, h=36):
    fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack('HHHH', h, w, 0, 0))


@contextlib.contextmanager
def terminal(server, demo=None, dimensions=(120, 36), width=None):
    m, s = pty.openpty()
    size(s, *dimensions)
    cmd = [str(BIN), '--socket', server.getsockname(), '--db', '/dev/null/test', 'tui']
    if width is not None:
        cmd += ["--width", str(width)]
    if demo is not None:
        cmd += ['--demo']
        if demo:
            cmd.append(demo)
    env = dict(os.environ, TERM='xterm-256color')
    env.pop('NO_COLOR', None)
    start = time.perf_counter_ns()
    p = subprocess.Popen(cmd, stdin=s, stdout=s, stderr=s, env=env)
    try:
        yield m, p, start
    finally:
        if p.poll() is None:
            p.terminate()
        p.wait(timeout=2)
        os.close(m)
        os.close(s)


def read_frame(fd, needle):
    raw = b''
    end = time.monotonic() + 2
    while needle not in raw or not raw.endswith(END):
        assert time.monotonic() < end and select.select([fd], [], [], 2)[0], (needle, raw[-240:])
        raw += os.read(fd, 16384)
    return raw


def frame(fd, needle, start=0):
    read_frame(fd, needle)
    return (time.perf_counter_ns() - start) / 1e6


def request(server):
    conn = server.accept()[0]
    conn.settimeout(2)
    with conn.makefile('rb') as reader:
        data = json.loads(reader.readline())
    return conn, data


def supply(server, snap=SNAP):
    conn, req = request(server)
    with conn:
        assert req['request'] == 'GetSnapshot'
        reply = dict(ok=True, protocol_version=1, idempotency_key=req['idempotency_key'],
                     payload={'Snapshot': dict(snap, captured_wall_s=int(time.time()))})
        conn.sendall((json.dumps(reply) + '\n').encode())


def test_local_startup():
    # Use the documented command pair with the default paths under a temporary home.
    with tempfile.TemporaryDirectory(dir='/tmp') as home:
        env = dict(HOME=home, PATH='/usr/bin:/bin', TERM='xterm-256color', ULTRA_BIND_HTTP='0')
        m, s = pty.openpty()
        size(s, 110, 15)
        cli = subprocess.Popen([str(BIN), 'tui'], stdin=s, stdout=s, stderr=s, env=env)
        daemon = None
        try:
            frame(m, b'ultra-daemon')
            daemon = subprocess.Popen([str(BIN.parent / 'ultra-daemon')], env=env,
                                      stdout=subprocess.DEVNULL)
            frame(m, b'LEDGER')
            report = subprocess.check_output([str(BIN), 'status', '--json'], env=env)
            data = json.loads(report)
            assert data['daemon_connected'] and data['doctor']['checks']
            assert not data['allowances']['colab_balance_recorded']
            assert b'No balance on record' in subprocess.check_output([str(BIN), 'status'], env=env)
            os.write(m, b'q')
            assert cli.wait(timeout=2) == 0
        finally:
            if cli.poll() is None:
                cli.terminate()
            cli.wait(timeout=2)
            os.close(m)
            os.close(s)
            if daemon is not None:
                daemon.send_signal(signal.SIGINT)
                daemon.wait(timeout=4)
    print('OK: default local startup, automatic connection and empty ledger')


def test_controls(server):
    # The default demo starts with two jobs. The next scene has a pending stop.
    with terminal(server, '', (110, 15)) as (m, _, _):
        frame(m, b'Pallas')
        os.write(m, b']')
        frame(m, b'stop request recorded')
        os.write(m, b'[')
        frame(m, b'Pallas')
        assert not select.select([server], [], [], .1)[0], 'scene change contacted daemon'
    for demo in ['01_empty_ledger', '04_both_lanes_active']:
        with terminal(server, demo) as (m, _, _):
            frame(m, b'Home')
            os.write(m, b'K')
            frame(m,b'')
            time.sleep(.2)
            os.write(m, b'\r')
            assert not select.select([server], [], [], .2)[0], "demo sent a daemon request"
            if select.select([m], [], [], .05)[0]:
                frame(m,b'')
            os.write(m, b'r')
            if select.select([m], [], [], .05)[0]:
                frame(m,b'')
            assert not select.select([server], [], [], 1.1)[0], "demo refresh contacted daemon"
    with terminal(server) as (m, _, _):
        supply(server)
        frame(m, b'Home')
        os.write(m, b'\x1b[200~K\r\x1b[201~')
        assert not select.select([server], [], [], .1)[0], "paste sent a daemon request"
        os.write(m, b'K')
        frame(m, b'l-gpu-01')
        time.sleep(.2)
        os.write(m, b'\r')
        conn, req = request(server)
        with conn:
            ids = req['request']['StopTargets']['lease_ids']
            assert sorted(ids) == sorted(lease['lease_id'] for lease in SNAP['active_leases'])
        frame(m, b'unconfirmed')
        supply(server)  # Refresh after an uncertain stop.
    print('OK: demo isolation, bracketed paste, exact targets, missing acknowledgement')


def test_focus(server):
    for demo, title, detail in [
        ('03', b'Measure', b'630'),
        ('07', b'TPSExperiments', b'32.2'),
        ('09', b'OFFLINE', b'710'),
    ]:
        with terminal(server, demo) as (m, _, _):
            frame(m, title)
            os.write(m, b'i')
            frame(m, detail)
            os.write(m, b'\x1b')
            frame(m, b'')
            assert not select.select([server], [], [], .1)[0], 'details contacted daemon'
    # No initial snapshot. Reject K + Enter, then recover on a valid read.
    with terminal(server) as (m, _, _):
        conn, req = request(server)
        assert req['request'] == 'GetSnapshot'
        conn.close()
        frame(m, b'available.')
        os.write(m, b'K\rr')
        supply(server)
        frame(m, b'TPSExperiments')
        os.write(m, b'r')
        conn, req = request(server)
        assert req['request'] == 'GetSnapshot'
        conn.close()
        frame(m, b'Reconnect')
        os.write(m, b'i')
        frame(m, b'charges')
        os.write(m, b'r')
        supply(server)
        frame(m, b'TPSExperiments')
    print('OK: three detail views, failed first read, lost connection and recovery')


def test_pages(server):
    with terminal(server, '07') as (m, proc, _):
        frame(m, b'TPSExperiments')
        size(m, 108, 26)
        proc.send_signal(signal.SIGWINCH)
        frame(m, b'Wait for Colab')
        for key, evidence in [
            (b'2', b'network'), (b'a', b'Coding'), (b'i', b'Audit'),
            (b'0', b'TPSExperiments'), (b'\t', b'32.2'),
            (b'1', b'credits'), (b'2', b'Before'), (b'?', b'Shift-Tab'),
        ]:
            os.write(m, key)
            frame(m, evidence)
        assert not select.select([server], [], [], .1)[0], 'page change contacted daemon'
    print('OK: 108x26, four pages, all checks, audit details and help')


def test_jobs(server):
    with terminal(server, '04', (88, 22)) as (m, proc, _):
        frame(m, b'Pallas')
        os.write(m, b'J')
        frame(m, b'20.817')
        os.write(m, b'j')
        frame(m, b'Pallas')
        os.write(m, b'i')
        frame(m, b'l-tpu-02')
        for width, height in [(110, 15), (64, 12), (88, 22)]:
            size(m, width, height)
            proc.send_signal(signal.SIGWINCH)
            frame(m, b'l-tpu-02')
        assert not select.select([server], [], [], .1)[0], 'Jobs demo contacted daemon'
    print('OK: job totals, selection and details at 88x22, 110x15 and 64x12')


def test_tab_width(server):
    # A clipped client should see the same characters and cursor positions
    # as a native terminal of the chosen width, including incremental redraws.
    def cycle(cols, limit):
        with terminal(server, '04', (cols, 28), width=limit) as (m, _, _):
            frames = [read_frame(m, b'Pallas')]
            for evidence in [b'20.817', b'credits', b'Before', b'Pallas']:
                os.write(m, b'\t')
                frames.append(read_frame(m, evidence))
            return frames

    assert cycle(140, 88) == cycle(88, None)
    assert cycle(80, 88) == cycle(80, None)
    bad = subprocess.run([str(BIN), 'tui', '--demo', '04', '--width', '63'], capture_output=True)
    assert bad.returncode == 2 and b'--width' in bad.stderr
    print('OK: matching terminal output on every tab at 88 columns and after a narrower launch')


def test_home_panels(server):
    with terminal(server, '04', (88, 22)) as (m, _, _):
        frame(m, b'Pallas')
        for key, evidence in [
            (b'j', b'Enter'), (b'\r', b'20.817'), (b'j', b'Pallas'),
            (b'\r', b'l-tpu-02'), (b'\x1b', b'CU means'),
            (b'\x1b', b'Enter'), (b'j', b'Usage'), (b'\r', b'Projects'),
            (b'j', b'abliteration'), (b'\r', b'0 / 320 CU'),
            (b'\x1b', b'Projects'), (b'\x1b', b'Enter'),
        ]:
            os.write(m, key)
            frame(m, evidence)
        assert not select.select([server], [], [], .1)[0], 'Panel navigation contacted daemon'
    print('OK: Home panel focus, job and project details, Esc return and demo isolation')


def test_short_window(server):
    # Start at the reported height. A resize after a larger first draw cannot
    # exercise the same path as launching directly in a short terminal.
    with terminal(server, '07', (110, 15)) as (m, proc, _):
        frame(m, b'TPSExperiments')
        for key, word in [(b'J', b'32.2'), (b'1', b'credits'), (b'2', b'Before')]:
            os.write(m, key)
            frame(m, word)
        size(m, 110, 11)
        proc.send_signal(signal.SIGWINCH)
        frame(m, b'110 x 11')
        size(m, 64, 12)
        proc.send_signal(signal.SIGWINCH)
        frame(m, b'network')
        os.write(m, b'q')
        assert proc.wait(timeout=2) == 0
        assert not select.select([server], [], [], .05)[0], 'demo sent a request'

    # Never authorize an invisible target. Use the private mock socket only.
    with terminal(server, dimensions=(64, 12)) as (m, proc, _):
        supply(server)
        frame(m, b'TPSExperiments')
        os.write(m, b'K')
        frame(m, b'l-tpu-02')
        size(m, 64, 11)
        proc.send_signal(signal.SIGWINCH)
        frame(m, b'64 x 11')
        time.sleep(.2)
        os.write(m, b'\r')
        assert not select.select([server], [], [], .08)[0], 'hidden stop sent a request'
        size(m, 64, 12)
        proc.send_signal(signal.SIGWINCH)
        frame(m, b'Confirm stop')
        time.sleep(.2)
        os.write(m, b'\r')
        conn, req = request(server)
        with conn:
            ids = req['request']['StopTargets']['lease_ids']
            assert sorted(ids) == sorted(job['lease_id'] for job in SNAP['active_leases'])
    print('OK: 110x15 launch, resize recovery, hidden controls and 64x12 confirmation')


def bench(server):
    samples = {k: [] for k in ['launch', 'tab', 'resize', 'during refresh']}
    for i in range(103):
        with terminal(server, '07_shutdown_awaiting_provider') as (m, _, start):
            elapsed = frame(m, b'Wait for Colab', start)
            if i >= 3:
                samples['launch'].append(elapsed)
            for key, word in [(b'1', b'credits'), (b'2', b'Before')] * 5:
                start = time.perf_counter_ns()
                os.write(m, key)
                elapsed = frame(m, word, start)
                if i >= 3:
                    samples['tab'].append(elapsed)
        with terminal(server, '07_shutdown_awaiting_provider', (80, 24)) as (m, p, _):
            frame(m, b'Wait for Colab')
            start = time.perf_counter_ns()
            size(m)
            p.send_signal(signal.SIGWINCH)
            elapsed = frame(m, b'Wait for Colab', start)
            if i >= 3:
                samples['resize'].append(elapsed)
        with terminal(server) as (m, _, _):
            supply(server)
            frame(m, b'Home')
            os.write(m, b'r')
            conn, req = request(server)
            with conn:
                assert req['request'] == 'GetSnapshot'
                start = time.perf_counter_ns()
                os.write(m, b'1')
                elapsed = frame(m, b'credits', start)
                assert elapsed < 250
                time.sleep(max(0, (250 - elapsed) / 1000))
            if i >= 3:
                samples['during refresh'].append(elapsed)
    for key, series in samples.items():
        p95 = sorted(series)[math.ceil(.95 * len(series)) - 1]
        print(key, len(series), 'p95', round(p95, 3), 'ms')
        assert p95 <= (16 if key == 'tab' else 50)
    with terminal(server, '07_shutdown_awaiting_provider') as (m, _, _):
        frame(m, b'Wait for Colab')
        assert not select.select([server, m], [], [], 60)[0]
    print('OK: 60 seconds idle, no output or daemon traffic')


if __name__ == '__main__':
    test_local_startup()
    with tempfile.TemporaryDirectory() as path, socket.socket(socket.AF_UNIX) as listener:
        listener.bind(os.path.join(path, 'mock'))
        listener.listen()
        listener.settimeout(2)
        test_controls(listener)
        test_focus(listener)
        test_pages(listener)
        test_jobs(listener)
        test_tab_width(listener)
        test_home_panels(listener)
        test_short_window(listener)
        if '--bench' in sys.argv:
            bench(listener)
