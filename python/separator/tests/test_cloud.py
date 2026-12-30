import json
import tempfile
import unittest
from pathlib import Path
from unittest.mock import MagicMock, patch
from uuid import uuid4

from k3_separator.cloud.content import Changed, Conflict, Invalid, snapshot
from k3_separator.cloud.providers import Bucket, profile
from k3_separator.cloud.session import Session, status
from k3_separator.cloud.transfer import Library


class Store:
    def __init__(self):
        self.objects = {}

    def keys(self, prefix):
        return [k for k in self.objects if k.startswith(prefix)]

    def read(self, key, limit):
        assert len(self.objects[key]) <= limit
        return self.objects[key]

    def create(self, key, value):
        if key in self.objects:
            raise Changed()
        self.objects[key] = value

    def delete(self, key):
        self.objects.pop(key, None)


class Transfers(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.store = Store()
        self.a = Library(self.store, self.root / "a", writable=True)
        self.b = Library(self.store, self.root / "b", writable=True)
        self.pid = str(uuid4())
        self.local = self.root / "first"
        self.other = self.root / "second"
        for name in (
            "source/song.mp3",
            "lyrics/song.lrc",
            "stems/accompaniment-a.wav",
            "stems/vocals-a.wav",
            "stems/backing-vocals-a.wav",
            "takes/t1-dry.wav",
            "takes/t1-mix.wav",
            "exports/other.wav",
            "lyrics-background.jpg",
        ):
            path = self.local / name
            path.parent.mkdir(exist_ok=True, parents=True)
            path.write_bytes(name.encode())
        self.doc = {
            "id": self.pid,
            "title": "Title",
            "source": "source/song.mp3",
            "lyrics": "lyrics/song.lrc",
            "schema_version": 1,
            "effects_schema_version": 1,
            "latency_compensation_ms": 0,
            "key_shift_semitones": 0,
            "separation": {
                "status": "ready",
                "details": {
                    "accompaniment": "stems/accompaniment-a.wav",
                    "vocals": "stems/vocals-a.wav",
                    "backing_vocals": "stems/backing-vocals-a.wav",
                    "provenance": {
                        "provider": "test",
                        "architecture": "test",
                        "checkpoint_id": "test",
                        "checkpoint_sha256": "a" * 64,
                        "profile": "fast",
                    },
                },
            },
            "takes": [
                {
                    "id": "t1",
                    "dry_audio": "takes/t1-dry.wav",
                    "mix_audio": "takes/t1-mix.wav",
                    "effect_preset": "studio",
                    "vocal_level_percent": 95,
                    "keep_backing_outro": True,
                }
            ],
        }
        self.save()

    def save(self):
        (self.local / "project.json").write_text(json.dumps(self.doc))

    def test_filtered_roundtrip_and_dedup(self):
        before = (self.local / "project.json").read_bytes()
        self.a.upload(self.pid, self.local)
        self.assertEqual(before, (self.local / "project.json").read_bytes())
        self.assertEqual(4, sum("/data/" in k for k in self.store.objects))
        self.assertNotIn(b"t1", self.a.manifest_bytes(self.pid))
        self.a.upload(self.pid, self.local, ["t1"])
        self.assertEqual(5, sum("/data/" in k for k in self.store.objects))
        self.a.upload(self.pid, self.local)
        self.b.download(self.pid, self.other)
        doc = json.loads((self.other / "project.json").read_text())
        self.assertNotIn("vocals", doc["separation"]["details"])
        (take,) = doc["takes"]
        self.assertNotIn("mix_audio", take)
        self.assertEqual(95, take["vocal_level_percent"])
        self.assertEqual(b"takes/t1-dry.wav", (self.other / take["dry_audio"]).read_bytes())

    def test_local_mix_render_does_not_create_a_pending_change(self):
        self.a.upload(self.pid, self.local, ["t1"])
        self.b.download(self.pid, self.other)
        path = self.other / "project.json"
        doc = json.loads(path.read_bytes())
        take = doc["takes"][0]
        take.update(mix_audio="takes/mix.wav", rendered_key_semitones=0, rendered_latency_ms=0)
        path.write_text(json.dumps(doc))
        remote = self.a.remote(self.pid)[1]["items"]
        base = self.b.base(self.pid)
        self.assertEqual(status(snapshot(self.pid, self.other)[1], remote, base), "same")
        self.b.upload(self.pid, self.other, ["t1"])
        self.assertEqual(self.a.remote(self.pid)[0], 1)
        take["vocal_level_percent"] = 70
        path.write_text(json.dumps(doc))
        self.assertEqual(status(snapshot(self.pid, self.other)[1], remote, base), "local")

    def test_reapply_cloud_lyrics_after_editing_a_restored_file(self):
        self.a.upload(self.pid, self.local)
        self.b.download(self.pid, self.other)
        (self.local / "lyrics/song.lrc").write_bytes(b"cloud revision")
        self.a.upload(self.pid, self.local)
        self.b.download(self.pid, self.other)
        path = self.other / "project.json"
        edited = self.other / json.loads(path.read_bytes())["lyrics"]
        edited.write_bytes(b"new local lyrics")
        # A fresh read-only profile has no common revision for this project.
        reader = Library(self.store, self.root / "read-only")
        with self.assertRaises(Conflict):
            reader.download(self.pid, self.other)
        reader.download(self.pid, self.other, choices={"lyrics": "cloud"})
        actual = self.other / json.loads(path.read_bytes())["lyrics"]
        self.assertEqual(actual.read_bytes(), b"cloud revision")
        self.assertEqual(edited.read_bytes(), b"new local lyrics")
        self.assertEqual(snapshot(self.pid, self.other)[1], reader.remote(self.pid)[1]["items"])

    def test_merge_and_conflicts(self):
        self.a.upload(self.pid, self.local)
        self.b.download(self.pid, self.other)
        (self.other / "lyrics-background.jpg").write_bytes(b"B")
        self.b.upload(self.pid, self.other)
        (self.local / "lyrics/song.lrc").write_bytes(b"new lyrics")
        self.a.upload(self.pid, self.local)
        self.a.download(self.pid, self.local)
        self.assertEqual(b"B", (self.local / "lyrics-background.jpg").read_bytes())
        self.doc["title"] = "local"
        self.save()
        path = self.other / "project.json"
        doc = json.loads(path.read_text())
        doc["title"] = "remote"
        path.write_text(json.dumps(doc))
        self.b.upload(self.pid, self.other)
        with self.assertRaises(Conflict):
            self.a.upload(self.pid, self.local)
        self.a.download(self.pid, self.local, choices={"title": "cloud"})
        self.assertEqual("remote", json.loads((self.local / "project.json").read_text())["title"])

    def test_tombstones_and_read_only(self):
        self.a.upload(self.pid, self.local, ["t1"])
        self.b.download(self.pid, self.other)
        self.b.delete(self.pid, "t1")
        self.a.upload(self.pid, self.local, ["t1"])
        self.assertNotIn(b"t1-dry", self.a.manifest_bytes(self.pid))
        self.assertFalse(any(k.startswith("take:") for k in self.a.remote(self.pid)[1]["items"]))
        self.b.delete(self.pid)
        with self.assertRaises(Changed):
            self.a.upload(self.pid, self.local)
        self.assertTrue((self.local / "takes/t1-dry.wav").exists())
        self.a.writable = False
        with self.assertRaises(PermissionError):
            self.a.delete(self.pid)
        with self.assertRaises(PermissionError):
            self.a.upload(self.pid, self.local)

    def test_resume_and_profile_isolation(self):
        events = []

        def new():
            return Session(
                self.root / "config",
                lambda event, **data: events.append((event, data)),
                lambda p: None,
            )

        conf = {
            "provider": "s3",
            "endpoint": "https://s3.example.com",
            "name": "main",
            "prefix": "k3/",
            "region": "test",
            "bucket": "songs",
            "readonly": False,
            "path_style": True,
        }
        scan = {"op": "scan", "root": str(self.root), "paths": {self.pid: str(self.local)}}
        store2 = Store()
        self.store.test = store2.test = lambda: None
        with (
            patch(
                "k3_separator.cloud.session.Bucket",
                side_effect=lambda p, keys: self.store if p["bucket"] == "songs" else store2,
            ),
            patch("k3_separator.cloud.session.credentials", return_value=["id", "test-secret"]),
        ):
            s = new()
            s.command(scan)
            s.connect(conf, ["id", "test-secret"], "save", False)
            self.assertIsNone(s.library)
            s.connect(conf, [], "activate", False)
            s.command({"op": "upload", "profile_id": s.config["active"], "ids": [self.pid]})
            s.command({"op": "pause"})
            s.connect(dict(conf, bucket="songs-two"), ["id", "test-secret"], "activate", False)
            s.step()
            self.assertFalse(store2.objects)
            self.assertFalse(s.pending)
            s.connect(conf, [], "activate", False)
            s = new()
            s.command(scan)
            s.step()
            self.assertTrue(s.paused)
            self.assertFalse(self.store.objects)
            s.command({"op": "retry"})
            s.step()
            self.assertTrue(self.store.objects)
            self.assertFalse(s.pending)
            for path in (self.root / "config").rglob("*.json"):
                self.assertNotIn("test-secret", path.read_text())
            self.assertNotIn("test-secret", str(events))

    def test_conditional_writes_and_bounded_streams(self):
        import io

        for provider in ("s3", "oss"):
            p = profile(
                {
                    "provider": provider,
                    "endpoint": "https://store.example.org",
                    "name": "test",
                    "prefix": "songs/",
                    "region": "test",
                    "bucket": "music",
                    "readonly": False,
                    "path_style": True,
                }
            )
            bucket = Bucket(p, ["example", "secret"])
            client = bucket.client = MagicMock()
            if provider == "s3":
                client.get_object.return_value = {"Body": io.BytesIO(b"hello")}
            else:
                client.get_object.return_value.body.iter_bytes.return_value = [b"he", b"llo"]
            self.assertEqual(b"hello", bucket.read("data", 5))
            bucket.create("data", b"hello")
            args, kwargs = client.put_object.call_args
            if provider == "s3":
                self.assertEqual("*", kwargs["IfNoneMatch"])
                self.assertEqual("songs/data", kwargs["Key"])
            else:
                self.assertTrue(args[0].forbid_overwrite)
                self.assertEqual("songs/data", args[0].key)
                with self.assertRaises(Invalid):
                    bucket.read("data", 2)
            bucket.readonly = True
            with self.assertRaises(PermissionError):
                bucket.delete("data")

    def test_independent_render_choices_merge_without_replacing_audio(self):
        self.a.upload(self.pid, self.local, ["t1"])
        self.b.download(self.pid, self.other)
        second = self.other / "project.json"
        doc = json.loads(second.read_bytes())
        doc["takes"][0]["effect_preset"] = "clean"
        second.write_text(json.dumps(doc))
        self.b.upload(self.pid, self.other, ["t1"])
        self.doc["takes"][0]["vocal_level_percent"] = 85
        self.save()
        self.a.upload(self.pid, self.local, ["t1"])
        self.a.download(self.pid, self.local)
        take = json.loads((self.local / "project.json").read_bytes())["takes"][0]
        self.assertEqual(take["vocal_level_percent"], 85)
        self.assertEqual(take["effect_preset"], "clean")
        self.assertTrue((self.local / take["dry_audio"]).exists())

    def test_keep_original_filename_and_reject_remote_paths(self):
        song = "source/蔡琴-愛斷情傷.mp3"
        (self.local / self.doc["source"]).rename(self.local / song)
        self.doc["source"] = song
        self.save()
        self.a.upload(self.pid, self.local)
        self.b.download(self.pid, self.other)
        self.assertEqual((self.other / song).read_bytes(), b"source/song.mp3")
        (key,) = [k for k in self.store.objects if "/revisions/" in k]
        doc = json.loads(self.store.objects[key])
        doc["items"]["source"]["filename"] = "../../outside.mp3"
        self.store.objects[key] = json.dumps(doc).encode()
        with self.assertRaises(Invalid):
            self.b.download(self.pid, self.other)
        self.assertFalse((self.root / "outside.mp3").exists())

    def test_skip_and_restore_take(self):
        self.a.upload(self.pid, self.local, ["t1"])
        self.b.download(self.pid, self.other, selected=[])
        self.assertEqual([], json.loads((self.other / "project.json").read_text())["takes"])
        self.b.download(self.pid, self.other)
        self.assertTrue((self.other / "takes/t1-dry.wav").is_file())
        self.assertFalse((self.other / "takes/t1-mix.wav").exists())

    def test_invalid_path_and_stale_deletion(self):
        self.a.upload(self.pid, self.local)
        revision, _ = self.a.remote(self.pid)
        self.doc["title"] = "changed"
        self.save()
        self.a.upload(self.pid, self.local)
        with self.assertRaises(Changed):
            self.b.delete(self.pid, expected=revision)
        self.doc["source"] = "../secret"
        self.save()
        with self.assertRaises(Invalid):
            self.a.upload(self.pid, self.local)

    def test_interrupted_download_reuses_only_verified_blocks(self):
        from k3_separator.cloud.content import BLOCK

        audio = self.local / "stems/accompaniment-a.wav"
        audio.write_bytes(b"a" * BLOCK + b"b" * BLOCK + b"end")
        self.a.upload(self.pid, self.local)
        interrupt = False

        def check():
            if interrupt:
                raise InterruptedError()

        def progress(done, total):
            nonlocal interrupt
            if done == BLOCK:
                interrupt = True

        self.b.check = check
        self.b.progress = progress
        with self.assertRaises(InterruptedError):
            self.b.download(self.pid, self.other)
        self.assertFalse(self.other.exists())
        parts = self.root / "b" / "parts" / self.pid
        cached = {p.name for p in parts.iterdir()}
        self.assertTrue(cached)
        self.b = Library(self.store, self.root / "b")
        with patch.object(self.store, "read", wraps=self.store.read) as reads:
            self.b.download(self.pid, self.other)
            self.assertFalse(
                any(args[0].split("/")[-1] in cached for args, _ in reads.call_args_list)
            )
        doc = json.loads((self.other / "project.json").read_bytes())
        self.assertEqual(
            audio.read_bytes(),
            (self.other / doc["separation"]["details"]["accompaniment"]).read_bytes(),
        )

    def test_identical_take_ids_keep_distinct_audio(self):
        self.a.upload(self.pid, self.local, ["t1"])
        self.b.download(self.pid, self.other, [])
        doc = json.loads((self.other / "project.json").read_bytes())
        doc["takes"] = self.doc["takes"]
        (self.other / "project.json").write_text(json.dumps(doc))
        (self.other / "takes/t1-dry.wav").write_bytes(b"other recording")
        self.b.upload(self.pid, self.other, ["t1"])
        self.a.download(self.pid, self.local)
        self.a.download(self.pid, self.local)
        takes = json.loads((self.local / "project.json").read_bytes())["takes"]
        self.assertEqual(len(takes), 2)
        self.assertEqual(
            {(self.local / t["dry_audio"]).read_bytes() for t in takes},
            {b"other recording", b"takes/t1-dry.wav"},
        )

    def test_conflict_cancel_and_skipped_change_keep_divergence(self):
        self.a.upload(self.pid, self.local)
        self.b.download(self.pid, self.other)
        first = self.other / "project.json"
        doc = json.loads(first.read_text())
        doc["title"] = "changed on B"
        first.write_text(json.dumps(doc))
        self.b.upload(self.pid, self.other)
        self.doc["title"] = "changed on A"
        self.save()
        before = dict(self.store.objects)
        with self.assertRaises(Conflict):
            self.a.upload(self.pid, self.local)
        self.a.upload(self.pid, self.local, choices={"*": "cloud"})
        self.assertEqual(before, self.store.objects)
        with self.assertRaises(Conflict):
            self.a.download(self.pid, self.local)

    def test_corruption_keeps_existing_project(self):
        self.a.upload(self.pid, self.local)
        self.b.download(self.pid, self.other)
        before = (self.other / "project.json").read_bytes()
        (self.local / "lyrics-background.jpg").write_bytes(b"changed")
        self.a.upload(self.pid, self.local)
        for key in self.store.keys("projects/"):
            if "/data/" in key:
                self.store.objects[key] = b"broken"
        with self.assertRaises(Invalid):
            self.b.download(self.pid, self.other)
        self.assertEqual(before, (self.other / "project.json").read_bytes())
        self.assertEqual(
            b"lyrics-background.jpg", (self.other / "lyrics-background.jpg").read_bytes()
        )
