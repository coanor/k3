"""One-way project transfers over a small conditional object-store interface."""

import json
import re
from concurrent.futures import ThreadPoolExecutor

import zstandard as zstd

from .content import (
    BLOCK,
    FIELDS,
    MAX_METADATA,
    Changed,
    Invalid,
    digest,
    discard_render_cache,
    encode,
    merge,
    require,
    snapshot,
    uuid,
    validate,
)
from .restore import restore


def atomic(path, value):
    path.parent.mkdir(parents=True, exist_ok=True)
    temp = path.with_suffix(".partial")
    temp.write_bytes(encode(value))
    temp.replace(path)


def empty():
    return {"version": 1, "items": {}, "removed": [], "deleted": False, "locations": {}}


def blocks(items):
    return {
        item["encoding"] + "/" + h
        for key, item in items.items()
        if key not in FIELDS
        for h in item["blocks"]
    }


def revisions(keys):
    result = {}
    for key in keys:
        match = re.fullmatch(r"projects/([a-f0-9-]{36})/revisions/([0-9]{16})\.json", key)
        if match:
            pid = uuid(match[1])
            result[pid] = max(result.get(pid, 0), int(match[2]))
    return result


class Library:
    def __init__(
        self,
        store,
        state,
        writable=False,
        check=lambda: None,
        progress=lambda done, total: None,
        verify=lambda stage: None,
    ):
        self.store = store
        self.state = state
        self.writable = writable
        self.check = check
        self.progress = progress
        self.verify = verify

    def base(self, pid):
        path = self.state / (uuid(pid) + ".json")
        return discard_render_cache(json.loads(path.read_bytes())) if path.exists() else {}

    def index(self):
        return revisions(self.store.keys("projects/"))

    def remote(self, pid):
        prefix = f"projects/{uuid(pid)}/revisions/"
        rev = revisions(self.store.keys(prefix)).get(pid, 0)
        if not rev:
            return 0, empty()
        doc = json.loads(self.store.read(f"{prefix}{rev:016}.json", MAX_METADATA))
        require(doc["version"] == 1 and isinstance(doc["removed"], list))
        if not doc["deleted"]:
            validate(discard_render_cache(doc["items"]))
        else:
            require(not doc["items"])
        require(set(doc["locations"]) == blocks(doc["items"]))
        require(all(type(n) is int and 0 < n <= rev for n in doc["locations"].values()))
        return rev, doc

    def manifest_bytes(self, pid):
        return encode(self.remote(pid)[1])

    def write_access(self):
        if not self.writable:
            raise PermissionError("Read-only storage")

    def publish(self, pid, revision, old, new):
        self.write_access()
        self.check()
        if self.remote(pid) != (revision, old):
            raise Changed()
        # Give reintroduced blocks a fresh generation, so delayed cleanup of an
        # older revision cannot delete bytes used by a later upload.
        new = dict(
            new,
            locations={
                name: old["locations"].get(name, revision + 1) for name in blocks(new["items"])
            },
        )
        if old == new:
            return
        prefix = f"projects/{pid}/"
        body = encode(new)
        require(len(body) <= MAX_METADATA)
        # Both providers support create-if-absent. A race for N+1 has one winner.
        self.store.create(f"{prefix}revisions/{revision + 1:016}.json", body)
        if revision:
            self.store.delete(f"{prefix}revisions/{revision:016}.json")
        for name in blocks(old["items"]) - blocks(new["items"]):
            self.store.delete(f"{prefix}data/{old['locations'][name]}/{name}")

    def delete(self, pid, take=None, expected=None):
        self.write_access()
        rev, doc = self.remote(pid)
        if expected is not None and rev != expected:
            raise Changed()
        if not rev or doc["deleted"]:
            return
        new = dict(empty(), deleted=True)
        if take is not None:
            removed = [
                k
                for k in doc["items"]
                if k.startswith("take:") and (k == take or k.startswith(f"take:{take}:"))
            ]
            require(len(removed) <= 1)
            new = dict(
                doc,
                items={k: v for k, v in doc["items"].items() if k not in removed},
                removed=doc["removed"] + removed,
            )
        self.publish(pid, rev, doc, new)

    def upload(self, pid, root, selected=(), choices=None, expected=None, checkpoint=None):
        self.write_access()
        rev, doc = self.remote(pid)
        if doc["deleted"]:
            raise Changed()
        before, local, paths = snapshot(pid, root, selected, self.check)
        original = local.copy()
        source = digest(encode(original))
        if expected and expected != source:
            raise Changed()
        if checkpoint and not expected:
            checkpoint(source)
        for key in doc["removed"]:
            if key.startswith("take:"):
                local.pop(key, None)
        merged, base = merge(local, doc["items"], self.base(pid), choices or {}, "local")
        validate(merged)
        prefix = f"projects/{pid}/data/"
        existing = set(self.store.keys(prefix + str(rev + 1) + "/"))
        jobs = [
            (paths[k], v)
            for k, v in merged.items()
            if k in paths and v == local.get(k) and v != doc["items"].get(k)
        ]
        total = sum(item["size"] for _, item in jobs)
        self.progress(0, total)

        def push(job):
            path, item = job
            with path.open("rb") as f:
                for sha in item["blocks"]:
                    self.check()
                    data = f.read(BLOCK)
                    require(digest(data) == sha)
                    name = item["encoding"] + "/" + sha
                    key = f"{prefix}{rev + 1}/{name}"
                    if name not in doc["locations"]:
                        encoded = (
                            zstd.ZstdCompressor(level=3).compress(data)
                            if item["encoding"] == "zstd"
                            else data
                        )
                        if key in existing:
                            require(self.store.read(key, BLOCK * 2) == encoded)
                        else:
                            try:
                                self.store.create(key, encoded)
                            except Changed:
                                require(self.store.read(key, BLOCK * 2) == encoded)
                    self.progress(len(data), total)
                require(not f.read(1))

        with ThreadPoolExecutor(2) as pool:
            list(pool.map(push, jobs))
        if snapshot(pid, root, selected, self.check)[:2] != (before, original):
            raise Changed()
        self.publish(pid, rev, doc, dict(doc, items=merged))
        atomic(self.state / (pid + ".json"), base)

    def download(self, pid, root, selected=None, choices=None):
        rev, doc = self.remote(pid)
        if not rev or doc["deleted"]:
            raise Changed()
        previous, local, paths = (
            snapshot(pid, root, check=self.check) if root.exists() else (None, {}, {})
        )
        cloud = {
            k: v
            for k, v in doc["items"].items()
            if not k.startswith("take:")
            or selected is None
            or k in selected
            or k.split(":")[1] in selected
        }
        merged, base = merge(cloud, local, self.base(pid), choices or {}, "cloud")
        validate(merged)
        cache = self.state / "parts" / pid
        cache.mkdir(parents=True, exist_ok=True)

        def fetch(jobs):
            total = sum(item["size"] for _, item in jobs.values())
            self.progress(0, total)

            def pull(job):
                import hashlib

                path, item = job
                sha = hashlib.sha256()
                with path.open("xb") as f:
                    for block in item["blocks"]:
                        self.check()
                        part = cache / block
                        data = (
                            part.read_bytes()
                            if part.exists() and part.stat().st_size <= BLOCK
                            else b""
                        )
                        if digest(data) != block:
                            name = item["encoding"] + "/" + block
                            key = f"projects/{pid}/data/{doc['locations'][name]}/{name}"
                            data = self.store.read(key, 2 * BLOCK)
                            if item["encoding"] == "zstd":
                                try:
                                    require(0 < zstd.frame_content_size(data) <= BLOCK)
                                    data = zstd.ZstdDecompressor(
                                        max_window_size=BLOCK // 1024
                                    ).decompress(
                                        data, max_output_size=BLOCK, allow_extra_data=False
                                    )
                                except zstd.ZstdError as error:
                                    raise Invalid("Invalid compressed data") from error
                            require(digest(data) == block)
                            part.write_bytes(data)
                        require(len(data) == min(BLOCK, item["size"] - f.tell()))
                        f.write(data)
                        sha.update(data)
                        self.progress(len(data), total)
                    require(sha.hexdigest() == item["sha"] and f.tell() == item["size"])

            with ThreadPoolExecutor(2) as pool:
                list(pool.map(pull, jobs.values()))
            if self.remote(pid) != (rev, doc):
                raise Changed()

        restore(pid, root, previous, local, paths, merged, fetch, self.verify, self.check)
        atomic(self.state / (pid + ".json"), base)
        for part in cache.iterdir():
            part.unlink()
