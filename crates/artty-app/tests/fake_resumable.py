"""A program that says how to resume it (OSC 7577), as an editor or agent
would: itself again, with `resumed`. Each start is logged (with its
arguments and pid), and every key it gets; `q` quits it. Then it waits for
keys, as one at its prompt does.

    python3 fake_resumable.py LOG [WORDS...]

WORDS: `quiet`, it doesn't say how; `then-quiet`, what it says to resume
it with is quiet; `slow-exit`, it takes a second to end when hung up (as an
agent saving its conversation might).
"""

import base64
import hashlib
import os
import signal
import sys
import time
import tty

log = sys.argv[1]
words = sys.argv[2:]


def note(line):
    with open(log, "a") as f:
        f.write(line + "\n")


note("started %s pid=%d" % (" ".join(words), os.getpid()))

if "slow-exit" in words:

    def hung_up(*_):
        time.sleep(1)
        os._exit(0)

    signal.signal(signal.SIGHUP, hung_up)

# (What it starts mustn't resume in its place.)
token = os.environ.pop("OSC7577_TOKEN", None)
if token and "quiet" not in words:
    argv = [sys.executable, os.path.abspath(__file__), log, "resumed"]
    if "slow-exit" in words:
        argv.append("slow-exit")
    if "then-quiet" in words:
        argv.append("quiet")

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

# (In the background, this stops it: only the foreground job gets here.)
tty.setraw(0)
sys.stdout.write("ready (%s)\r\n" % ("token" if token else "no token"))
sys.stdout.flush()
while True:
    keys = os.read(0, 1024)
    if not keys:
        break
    note("got %r pid=%d" % (keys, os.getpid()))
    if b"q" in keys:
        break
