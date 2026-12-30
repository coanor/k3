"""Project projection. Object names and restored paths are always generated locally."""

import hashlib
import json
import re
from uuid import UUID

BLOCK = 8 << 20
MAX_FILE = 4 << 30
MAX_PROJECT = 32 << 30
MAX_METADATA = 4 << 20
HASH = re.compile("[a-f0-9]{64}")
IDENTIFIER = re.compile(r"[A-Za-z0-9][A-Za-z0-9_.+-]{0,159}")
TYPES = {
    "source": ("mp3", "wav", "flac", "ogg", "opus", "aac", "m4a", "mp4", "wma", "aiff"),
    "lyrics": ("lrc", "txt", "krc", "yrc", "json"),
    "background": ("jpg",),
    "accompaniment": ("wav",),
    "take": ("wav", "flac"),
}
FIELDS = ("title", "latency_compensation_ms", "key_shift_semitones", "effects_schema_version")
# The project key and recording timing are authoritative. The rendered_* fields
# describe the disposable local mix and change on first playback.
RENDER = (
    "effect_preset",
    "recording_timing",
    "vocal_level_percent",
    "keep_backing_outro",
)
MODEL = ("provider", "architecture", "checkpoint_id", "checkpoint_sha256")


class Invalid(ValueError):
    """Unsafe or corrupt input."""


class Changed(Exception):
    """A newer revision is available."""


class Conflict(Exception):
    def __init__(self, fields):
        self.fields = fields
        super().__init__("Choose a version for each conflict")


def require(condition):
    if not condition:
        raise Invalid("Invalid project content")


def uuid(value):
    require(str(UUID(value)) == value)
    return value


def encode(value):
    return json.dumps(value, sort_keys=True, allow_nan=False, separators=(",", ":")).encode()


def digest(data):
    return hashlib.sha256(data).hexdigest()


def safe_file(root, name):
    require(isinstance(name, str) and "\\" not in name and ":" not in name)
    parts = name.split("/")
    require(all(p not in ("", ".", "..") for p in parts))
    path = root
    for part in parts:
        path = path / part
        require(not path.is_symlink() and not getattr(path, "is_junction", lambda: False)())
    require(path.resolve().is_relative_to(root.resolve()))
    return path


def document(root):
    require(not root.is_symlink())
    path = safe_file(root, "project.json")
    require(path.stat().st_size <= MAX_METADATA)
    doc = json.loads(path.read_bytes())
    require(doc["schema_version"] == 1 and doc["separation"]["status"] != "running")
    return doc


def describe(path, kind, check):
    ext = path.suffix[1:].lower()
    require(ext in TYPES[kind] and 0 < path.stat().st_size <= MAX_FILE)
    sha = hashlib.sha256()
    blocks = []
    with path.open("rb") as f:
        while data := f.read(BLOCK):
            check()
            sha.update(data)
            blocks.append(digest(data))
    return {
        "ext": ext,
        "size": path.stat().st_size,
        "sha": sha.hexdigest(),
        "blocks": blocks,
        "encoding": "zstd" if ext in ("wav", "lrc", "txt", "json", "yrc") else "raw",
    }


def snapshot(pid, root, selected=None, check=lambda: None):
    doc = document(root)
    require(doc["id"] == uuid(pid))
    items = {k: doc.get(k, 0) for k in FIELDS}
    paths = {}
    details = doc["separation"].get("details", {})
    banned = {details.get(k) for k in ("vocals", "backing_vocals")}
    banned.update(t.get("mix_audio") for t in doc["takes"])

    def add(kind, name, take=None):
        if not name:
            return
        folder = {"accompaniment": "stems", "take": "takes"}.get(kind, kind)
        if kind != "background":
            require(name.startswith(folder + "/") and name.count("/") == 1)
        require(name not in banned)
        if kind != "background":
            require(not name.split("/")[-1].lower().startswith(("vocals-", "backing-vocals-")))
        path = safe_file(root, name)
        if not path.is_file():
            require(kind != "source")
            return
        if kind == "accompaniment":
            require(re.fullmatch(r"accompaniment(?:-[\w.-]+)?\.wav", path.name))
        if kind == "take":
            require(IDENTIFIER.fullmatch(take["id"]) and path.stem == take["id"] + "-dry")
        item = describe(path, kind, check)
        key = kind
        if kind in ("source", "lyrics"):
            prefix = rf"^k3-{item['sha'][:12]}(?:~[a-f0-9]{{8}})?-"
            item["filename"] = re.sub(prefix, "", path.name, count=1)
        if kind == "take":
            tid = take["id"].removesuffix("-" + item["sha"][:12])
            key = f"take:{tid}:{item['sha']}"
            item["render"] = {k: take[k] for k in RENDER if k in take}
        if kind == "accompaniment":
            model = details["provenance"]
            item["model"] = {k: model[k] for k in (*MODEL, "profile")}
            if backing := model.get("backing_vocals_model"):
                item["model"]["backing_vocals_model"] = {k: backing[k] for k in MODEL}
        paths[key] = path
        items[key] = item

    add("source", doc["source"])
    add("lyrics", doc.get("lyrics"))
    add("background", "lyrics-background.jpg")
    if doc["separation"]["status"] == "ready":
        add("accompaniment", details["accompaniment"])
    for take in doc["takes"]:
        if selected is None or take["id"] in selected:
            add("take", take["dry_audio"], take)
    require("source" in items)
    validate(items)
    return doc, items, paths


def discard_render_cache(items):
    """Accept the earlier draft manifest without comparing local mix metadata."""
    for key, item in items.items():
        if key.startswith("take:"):
            item["render"].pop("rendered_key_semitones", None)
            item["render"].pop("rendered_latency_ms", None)
    return items


def validate(items):
    require(all(k in items for k in (*FIELDS, "source")))
    require(isinstance(items["title"], str) and 0 < len(items["title"].strip()) <= 4096)
    require(-12 <= items["key_shift_semitones"] <= 6)
    require(abs(items["latency_compensation_ms"]) < 2**31 and items["effects_schema_version"] == 1)
    size = 0
    for key, item in items.items():
        if key in FIELDS:
            continue
        kind = key.split(":")[0]
        require(kind in TYPES and item["ext"] in TYPES[kind])
        require(item["encoding"] in ("raw", "zstd") and HASH.fullmatch(item["sha"]))
        require(
            0 < item["size"] <= MAX_FILE
            and len(item["blocks"]) == (item["size"] + BLOCK - 1) // BLOCK
        )
        require(all(HASH.fullmatch(h) for h in item["blocks"]))
        size += item["size"]
        if kind == "take":
            _, name, sha = key.split(":")
            require(IDENTIFIER.fullmatch(name) and sha == item["sha"] and "accompaniment" in items)
            require(set(item["render"]) <= set(RENDER))
        else:
            require(key == kind)
        if kind in ("source", "lyrics"):
            name = item["filename"]
            require(isinstance(name, str) and 0 < len(name.encode()) <= 255)
            require(not re.search(r'[<>:"/\\|?*\x00-\x1f]', name))
            require(name.lower().endswith("." + item["ext"]))
            require(not re.match(r"(?i)^(?:con|prn|aux|nul|com\d|lpt\d)\.", name))
            require(not name.lower().startswith(("vocals-", "backing-vocals-")))
        if kind == "accompaniment":
            require(HASH.fullmatch(item["model"]["checkpoint_sha256"]))
    require(size <= MAX_PROJECT)


def merge(source, destination, base, choices, side):
    result = destination.copy()
    common = base.copy()
    conflicts = []
    for key, value in source.items():
        old = destination.get(key)
        # Same dry recording, distinct editable render choices. An independent
        # change to timing must not suppress an edit to the effect preset.
        if key.startswith("take:") and old is not None and value != old:
            render = old["render"].copy()
            prior = base.get(key, {}).get("render", {})
            shared = prior.copy()
            for field in RENDER:
                incoming = value["render"].get(field)
                current = render.get(field)
                if incoming != current and incoming == prior.get(field):
                    continue
                if incoming != current and current != prior.get(field):
                    name = f"{key}/{field}"
                    choice = choices.get(name, choices.get("*"))
                    if choice not in ("local", "cloud"):
                        conflicts.append(name)
                        continue
                    if choice != side:
                        continue
                for target in (shared, render):
                    if field in value["render"]:
                        target[field] = incoming
                    else:
                        target.pop(field, None)
            result[key] = dict(old, render=render)
            common[key] = dict(old, render=shared)
            continue
        if value != old and old is not None:
            if value == base.get(key):
                continue
            if old != base.get(key):
                choice = choices.get(key, choices.get("*"))
                if choice not in ("local", "cloud"):
                    conflicts.append(key)
                    continue
                if choice != side:
                    continue
        result[key] = common[key] = value
    if conflicts:
        raise Conflict(conflicts)
    return result, common
