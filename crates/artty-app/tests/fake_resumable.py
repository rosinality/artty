"""A program that says how to resume it (OSC 7577), as an editor or agent
would: itself again, with `resumed`. Each start is logged (with its
arguments and pid); then it waits for keys, as one at its prompt does.

    python3 fake_resumable.py LOG [WORDS...]
"""

import base64
import hashlib
import os
import sys
import time
import tty

log = sys.argv[1]
with open(log, "a") as f:
    f.write("started %s pid=%d\n" % (" ".join(sys.argv[2:]), os.getpid()))

# (What it starts mustn't resume in its place.)
token = os.environ.pop("OSC7577_TOKEN", None)
if token:
    argv = [sys.executable, os.path.abspath(__file__), log, "resumed"]

    def b64(text):
        return base64.b64encode(text.encode()).decode()

    body = "pid=%d:time=%d:argv=%s:cwd=%s" % (
        os.getpid(),
        int(time.time()),
        ",".join(map(b64, argv)),
        b64(os.getcwd()),
    )
    mac = hashlib.sha256(("%s:%s" % (body, token)).encode()).hexdigest()
    sys.stdout.write("\x1b]7577;%s:mac=%s\x1b\\" % (body, mac))

tty.setraw(0)
sys.stdout.write("ready (%s)\r\n" % ("token" if token else "no token"))
sys.stdout.flush()
while os.read(0, 1024):
    pass
