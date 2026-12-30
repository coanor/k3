"""Serialized GUI commands, durable queues and metadata-only refresh."""

import json
import threading
import time
from pathlib import Path

from .content import (
    Changed,
    Conflict,
    Invalid,
    digest,
    discard_render_cache,
    document,
    encode,
    require,
    snapshot,
    uuid,
)
from .providers import Bucket, credentials, profile
from .transfer import Library, atomic


def load(path, default):
    return json.loads(path.read_bytes()) if path.exists() else default


def status(local, remote, base):
    left = right = False
    for key in local.keys() | remote.keys():
        a, b = local.get(key), remote.get(key)
        if a == b or (b is None and key.startswith("take:")):
            continue
        if a is None or a == base.get(key):
            right = True
        elif b is None or b == base.get(key):
            left = True
        else:
            return "conflict"
    return "both" if left and right else "local" if left else "cloud" if right else "same"


class Session:
    def __init__(self, folder, send, verify):
        self.folder = folder
        self.send = send
        self.verify = verify
        self.config = load(folder / "profiles.json", {"active": "", "profiles": {}})
        self.keys = {}
        self.interrupt = threading.Event()
        self.recording = threading.Event()
        self.root = None
        self.local = {}
        self.library = None
        self.pending = []
        self.cache = {}
        self.paused = False
        self.failed = False
        self.offline = False
        self.retry_at = 0
        self.lock = threading.Lock()

    def check(self):
        if self.interrupt.is_set() or self.recording.is_set():
            raise InterruptedError()

    def progress(self, delta, total):
        with self.lock:
            if not delta:
                self.start = time.monotonic()
                self.done = 0
            self.done += delta
            speed = self.done / max(0.1, time.monotonic() - self.start)
            self.send("progress", done=self.done, total=total, speed=int(speed))

    def profiles(self):
        self.send("profiles", **self.config)

    def connect(self, values, keys, operation, remember):
        p = profile(values)
        ref = p["ref"]
        if keys and any(keys):
            require(all(keys))
            self.keys[ref] = keys
            if not remember:
                self.send("status", code="session")
            if remember:
                try:
                    credentials(ref, keys)
                except Exception:  # noqa: BLE001 - keep provider errors out of the GUI and logs
                    self.send("status", code="session")
        if operation == "activate":
            credentials_pair = self.keys.get(ref) or credentials(ref)
            store = Bucket(p, credentials_pair)
            store.test()
            self.config["active"] = ref
        self.config["profiles"][ref] = p
        atomic(self.folder / "profiles.json", self.config)
        self.profiles()
        if operation == "activate":
            self.startup()
        else:
            self.send("status", code="saved")

    def startup(self):
        self.library = None
        self.cache = {}
        self.pending = []
        self.failed = self.offline = self.paused = False
        self.profiles()
        ref = self.config["active"]
        if not ref or not self.root:
            self.send("rows", rows=[], cached=False)
            return
        p = self.config["profiles"][ref]
        require(profile(p)["ref"] == ref)
        self.state = self.folder / ref / digest(str(self.root).encode())
        self.cache = load(self.state / "index.json", {})
        queue = load(self.state / "queue.json", {})
        self.pending = queue.get("tasks", [])
        self.paused = queue.get("paused", False)
        self.rows(cached=True, fast=True)
        self.queue_info()
        pair = self.keys.get(ref)
        if not pair:
            try:
                pair = credentials(ref)
            except Exception:  # noqa: BLE001 - OS credential backends may be unavailable
                pair = None
        if not pair:
            self.send("status", code="credentials")
            return
        self.library = Library(
            Bucket(p, pair), self.state, not p["readonly"], self.check, self.progress, self.verify
        )
        self.refresh()

    def rows(self, cached=False, fast=False):
        rows = []
        for pid, entry in self.cache.items():
            remote = discard_render_cache(entry["items"])
            name = "only"
            if pid in self.local:
                name = entry.get("status", "same")
                if not fast:
                    try:
                        _, here, paths = snapshot(pid, self.local[pid], check=self.check)
                        entry["local_takes"] = {
                            path.stem.removesuffix("-dry"): key
                            for key, path in paths.items()
                            if key.startswith("take:") and key in remote
                        }
                        name = status(here, remote, self.library.base(pid))
                    except (OSError, ValueError, KeyError):
                        name = "conflict"
                entry["status"] = name
            rows.append(
                {
                    "id": pid,
                    "title": remote["title"],
                    "state": name,
                    "local_takes": list(entry.get("local_takes", {})),
                    "takes": [k for k in remote if k.startswith("take:")],
                }
            )
        self.send("rows", rows=rows, cached=cached)

    def refresh(self):
        if not self.library:
            return
        try:
            entries = {}
            for pid, rev in self.library.index().items():
                self.check()
                if self.cache.get(pid, {}).get("revision") == rev:
                    entries[pid] = self.cache[pid]
                else:
                    current, doc = self.library.remote(pid)
                    if current and not doc["deleted"]:
                        entries[pid] = {"revision": current, "items": doc["items"]}
            self.cache = entries
            self.rows()
            atomic(self.state / "index.json", entries)
            self.offline = False
            self.send("status", code="connected")
        except InterruptedError:
            raise
        except Exception:  # noqa: BLE001 - keep provider errors out of the GUI and logs
            self.rows(cached=True, fast=True)
            self.offline = True
            self.retry_at = time.monotonic() + 30
            self.send("status", code="offline")

    def queue_info(self):
        if self.config["active"] and self.root:
            atomic(self.state / "queue.json", {"tasks": self.pending, "paused": self.paused})
        self.send("queue", tasks=self.pending, paused=self.paused, failed=self.failed)

    def command(self, cmd):
        op = cmd["op"]
        if op == "scan":
            root = Path(cmd["root"]).resolve()
            self.local = {
                uuid(k): Path(v)
                for k, v in cmd["paths"].items()
                if Path(v).parent.resolve() == root and not Path(v).is_symlink()
            }
            if root != self.root or not self.library:
                self.root = root
                self.startup()
            else:
                self.refresh()
        elif op in ("save", "activate"):
            self.connect(cmd["profile"], cmd["keys"], op, cmd["remember"])
        elif op == "disconnect":
            self.config["active"] = ""
            atomic(self.folder / "profiles.json", self.config)
            self.startup()
        elif op == "profiles":
            self.profiles()
        elif op == "refresh":
            self.refresh()
        elif op in ("pause", "retry", "cancel", "resolve"):
            self.paused = op == "pause"
            if op == "cancel" and self.pending:
                self.pending.pop(0)
                if not self.offline:
                    self.send("status", code="connected")
            if op == "resolve" and self.pending:
                self.pending[0]["choices"] = cmd["choices"]
            if op == "retry":
                if self.pending:
                    self.pending[0].pop("choices", None)
                if self.offline:
                    self.refresh()
            self.failed = False
            self.queue_info()
        elif op in ("upload", "download", "delete"):
            require(self.library and cmd["profile_id"] == self.config["active"])
            if op != "download":
                self.library.write_access()
            for pid in cmd["ids"]:
                uuid(pid)
                if op == "upload":
                    require(pid in self.local)
                if op == "delete":
                    require(pid in self.cache)
                task = {
                    "op": op,
                    "id": pid,
                    "take": cmd.get("take"),
                    "selected": cmd.get("selected"),
                    "open": cmd.get("open", False),
                }
                if op == "delete":
                    task["revision"] = self.cache[pid]["revision"]
                    if task["take"] is not None:
                        task["take"] = self.cache[pid]["local_takes"][task["take"]]
                if task not in self.pending:
                    self.pending.append(task)
            self.queue_info()

    def checkpoint(self, value):
        self.pending[0]["checkpoint"] = value
        self.queue_info()

    def step(self):
        if self.recording.is_set() or self.interrupt.is_set():
            return
        if self.offline and time.monotonic() >= self.retry_at:
            self.refresh()
        if not self.pending or self.paused or self.offline or self.failed or not self.library:
            return
        task = self.pending[0]
        pid, op = task["id"], task["op"]
        path = self.local.get(pid, self.root / pid)
        self.send("status", code="working")
        try:
            require(path.parent.resolve() == self.root and not path.is_symlink())
            rev, remote = self.library.remote(pid)
            if remote["deleted"] and op == "upload":
                self.pending.pop(0)
                self.queue_info()
                self.send("status", code="deleted")
                return
            source = digest(encode(document(path))) if path.exists() else ""
            if task.get("choices") and (
                task.get("revision") != rev or task.get("source") != source
            ):
                task.pop("choices")
            if op == "delete":
                self.library.delete(pid, task["take"], task["revision"])
            elif op == "upload":
                self.library.upload(
                    pid,
                    path,
                    task["selected"] or [],
                    task.get("choices"),
                    expected=task.get("checkpoint"),
                    checkpoint=self.checkpoint,
                )
            else:
                self.library.download(pid, path, task["selected"], task.get("choices"))
                self.local[pid] = path
                self.send("downloaded", id=pid, open=task["open"])
            self.pending.pop(0)
            self.queue_info()
            self.refresh()
        except InterruptedError:
            return
        except Conflict as error:
            self.failed = True
            task.update(revision=rev, source=source)
            self.queue_info()
            self.send("conflict", fields=error.fields)
        except (Changed, Invalid, PermissionError, ValueError, KeyError, FileNotFoundError):
            self.failed = True
            self.queue_info()
            self.send("status", code="deleteFailed" if op == "delete" else "failed")
        except Exception:  # noqa: BLE001 - keep provider errors out of the GUI and logs
            self.offline = True
            self.retry_at = time.monotonic() + 30
            self.send("status", code="offline")
