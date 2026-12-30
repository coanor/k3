"""Stage and validate downloaded files before replacing project.json."""

import contextlib
import hashlib
import os
import shutil
import tempfile
from pathlib import Path
from uuid import uuid4

from .content import FIELDS, Changed, document, encode, require, safe_file


@contextlib.contextmanager
def project_lock(root):
    with safe_file(root, ".project.lock").open("a+b") as lock:
        if os.name == "nt":
            import msvcrt

            lock.seek(0)
            msvcrt.locking(lock.fileno(), msvcrt.LK_NBLCK, 1)
        else:
            import fcntl

            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        yield


def restore(pid, root, previous, local, paths, merged, fetch, verify, check):
    require(not root.is_symlink() and root.parent.is_dir())
    with tempfile.TemporaryDirectory(dir=root.parent, prefix=".k3-transfer-") as temp:
        stage = Path(temp) / "ready"
        for folder in ("source", "lyrics", "stems", "takes", "exports"):
            (stage / folder).mkdir(parents=True)
        doc = dict(
            previous
            or {
                "schema_version": 1,
                "id": pid,
                "lyrics": None,
                "takes": [],
                "separation": {"status": "not_requested"},
            }
        )
        doc.update({k: merged[k] for k in FIELDS})
        jobs = {}
        takes = {t["id"]: t.copy() for t in doc["takes"]}
        for key, item in merged.items():
            if key in FIELDS or item == local.get(key):
                continue
            suffix = item["sha"] + "." + item["ext"]
            if key == "background":
                name = "lyrics-background.jpg"
            elif key == "accompaniment":
                name = "stems/accompaniment-" + suffix
                doc["separation"] = {
                    "status": "ready",
                    "details": {"accompaniment": name, "provenance": item["model"]},
                }
                for take in takes.values():
                    take.pop("mix_audio", None)
            elif key.startswith("take:"):
                tid = paths[key].stem.removesuffix("-dry") if key in paths else key.split(":")[1]
                if key not in local and tid in takes:
                    tid += "-" + item["sha"][:12]
                    require(tid not in takes)
                name = f"takes/{tid}-dry.{item['ext']}"
                takes[tid] = dict(id=tid, dry_audio=name, **item["render"])
            else:
                name = key + "/" + item["filename"]
                if previous and safe_file(root, name).exists():
                    # Keep existing files in place until the new manifest commits.
                    prefix = f"{key}/k3-{item['sha'][:12]}"
                    name = f"{prefix}-{item['filename']}"
                    # A previous restore of these bytes may have since been edited.
                    # Reserve a distinct path without replacing that local copy.
                    if safe_file(root, name).exists():
                        name = f"{prefix}~{uuid4().hex[:8]}-{item['filename']}"
                doc[key] = name
            if key not in paths or paths[key] != root / name or local[key]["sha"] != item["sha"]:
                jobs[key] = (stage / name, item)
        doc["takes"] = list(takes.values())
        fetch(jobs)
        (stage / "project.json").write_bytes(encode(doc))
        verify(stage)
        check()
        if previous is None:
            if root.exists():
                raise Changed()
            stage.rename(root)
            return
        with project_lock(root):
            if document(root) != previous:
                raise Changed()
            for key, path in paths.items():
                if key in jobs:
                    with path.open("rb") as f:
                        if hashlib.file_digest(f, "sha256").hexdigest() != local[key]["sha"]:
                            raise Changed()
            added = []
            backup = Path(temp) / "old.jpg"
            background = safe_file(root, "lyrics-background.jpg")
            try:
                for key, (path, item) in jobs.items():
                    dest = safe_file(root, path.relative_to(stage).as_posix())
                    dest.parent.mkdir(exist_ok=True)
                    if key == "background":
                        if dest.exists():
                            shutil.copyfile(dest, backup)
                        path.replace(dest)
                    else:
                        if dest.exists():
                            with dest.open("rb") as f:
                                require(hashlib.file_digest(f, "sha256").hexdigest() == item["sha"])
                            continue
                        os.link(path, dest)
                    added.append(dest)
                (stage / "project.json").replace(root / "project.json")
            except BaseException:
                for dest in added:
                    if dest == background and backup.exists():
                        backup.replace(background)
                    else:
                        dest.unlink(missing_ok=True)
                raise
