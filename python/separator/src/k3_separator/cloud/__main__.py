"""Private JSON-lines protocol. No credentials in arguments, events or tracebacks."""

import json
import queue
import sys
import threading
from pathlib import Path

from .content import require
from .session import Session


def main():
    commands = queue.Queue()
    confirmation = queue.Queue()
    output = threading.Lock()

    def send(event, **values):
        with output:
            print(json.dumps(dict(event=event, **values)), flush=True)

    def verify(stage):
        send("validate", stage=str(stage))
        require(confirmation.get(timeout=30))

    session = Session(Path(sys.argv[1]), send, verify)

    def process():
        while True:
            try:
                try:
                    cmd = commands.get(timeout=0.3)
                except queue.Empty:
                    session.step()
                    continue
                if commands.empty():
                    session.interrupt.clear()
                session.command(cmd)
            except InterruptedError:
                continue
            except Exception:  # noqa: BLE001 - never expose credentials in SDK errors
                send("status", code="failed")

    worker = threading.Thread(target=process, daemon=True)
    worker.start()
    for line in sys.stdin:
        cmd = json.loads(line)
        op = cmd["op"]
        if op == "validated":
            confirmation.put(cmd["ok"])
        elif op == "recording":
            (session.recording.set if cmd["busy"] else session.recording.clear)()
        else:
            if op in ("pause", "cancel", "activate", "disconnect", "scan"):
                session.interrupt.set()
            commands.put(cmd)
    session.interrupt.set()


if __name__ == "__main__":
    main()
