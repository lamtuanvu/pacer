"""The terminal driver from test/commands-endpoint.test.ts, shared by native CLI cases."""
import json
import os
import pty
import select
import signal
import subprocess
import sys
import time
import termios

steps = json.loads(sys.argv[1])
master, slave = pty.openpty()
proc = subprocess.Popen(sys.argv[2:], stdin=slave, stdout=slave, stderr=slave,
                        close_fds=True, start_new_session=True)
os.close(slave)
output = b''
try:
    for prompt, answer in steps:
        marker = len(output)
        deadline = time.monotonic() + 15
        while prompt.encode() not in output[marker:]:
            if proc.poll() is not None:
                raise RuntimeError('terminal exited before prompt: ' + prompt)
            if time.monotonic() > deadline:
                raise RuntimeError('terminal prompt timed out: ' + prompt)
            if select.select([master], [], [], 0.1)[0]:
                output += os.read(master, 65536)
        os.write(master, (answer + '\n').encode())
    deadline = time.monotonic() + 15
    while True:
        if time.monotonic() > deadline:
            raise RuntimeError('terminal exit timed out')
        if select.select([master], [], [], 0.1)[0]:
            try:
                chunk = os.read(master, 65536)
                if not chunk:
                    break
                output += chunk
            except OSError:
                break
        elif proc.poll() is not None:
            break
    proc.wait(timeout=3)
    if not termios.tcgetattr(master)[3] & termios.ECHO:
        raise RuntimeError('terminal echo was not restored')
    sys.stdout.buffer.write(output.replace(b'\r\n', b'\n'))
    sys.exit(proc.returncode)
finally:
    try:
        os.killpg(proc.pid, signal.SIGKILL)
    except ProcessLookupError:
        pass
    proc.wait()
    os.close(master)
