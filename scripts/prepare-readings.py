"""Regenerate the two embedded reading tables from pinned dictionary releases."""

import csv
import hashlib
import io
import subprocess
import tarfile
import zlib
from pathlib import Path


DEST = Path(__file__).resolve().parents[1] / "crates/k3-gui/assets/readings"


def fetch(url, digest):
    data = subprocess.check_output(["curl", "-fsSL", "--max-time", "60", url])
    if hashlib.sha256(data).hexdigest() != digest:
        raise ValueError(f"Unexpected dictionary content at {url}")
    return data


def write(name, entries):
    rows = "".join(f"{key}\t{entries[key]}\n" for key in sorted(entries))
    (DEST / name).write_bytes(zlib.compress(rows.encode(), 9))


def japanese():
    data = fetch(
        "https://Lindera.dev/mecab-ipadic-2.7.0-20250920.tar.gz",
        "a7ba9f645ffe7094e56ae1c4a81d100df8fbb1e28bbe1792622e9728e162db3d",
    )
    words = {}
    with tarfile.open(fileobj=io.BytesIO(data)) as archive:
        for member in archive:
            if member.name.endswith("/COPYING"):
                notice = archive.extractfile(member).read().rstrip(b"\xf7\r\n")
                (DEST / "IPADIC.txt").write_bytes(notice + b"\n")
            if not member.name.endswith(".csv"):
                continue
            for row in csv.reader(io.TextIOWrapper(archive.extractfile(member), "utf-8")):
                key = row[0]
                if not any("一" <= c <= "鿿" for c in key) or row[11] == "*":
                    continue
                # Prefer ordinary vocabulary over names, then the lowest lexical cost.
                entry = (row[5] == "固有名詞", int(row[3]), row[11])
                words[key] = min(words.get(key, entry), entry)
    write("kana.z", {key: entry[2] for key, entry in words.items()})


def cantonese():
    data = fetch(
        "https://static.crates.io/crates/rust-canto/rust-canto-0.3.4.crate",
        "bd56c6624e77ee0d3b8cbdbfa8211b9dcf168c59844db7caeaa5b0278cb568f2",
    )
    variants = fetch(
        "https://raw.githubusercontent.com/BYVoid/OpenCC/ver.1.1.9/data/dictionary/TSCharacters.txt",
        "6b5a0a799bea2bb22c001f635eaa3fc2904310f0c08addbff275477a80ecf09a",
    )
    simplified = {ord(line[0]): line.split()[1] for line in variants.decode().splitlines()}
    entries = {}
    with tarfile.open(fileobj=io.BytesIO(data)) as archive:
        for table in ("chars", "words"):
            source = archive.extractfile(f"rust-canto-0.3.4/data/{table}.tsv")
            for line in io.TextIOWrapper(source, "utf-8"):
                key, reading, *weights = line.strip().split("\t")
                if len(key) != len(reading.split()):
                    continue
                weight = int(weights[0].rstrip("%")) if weights else 100
                if key not in entries or weight > entries[key][0]:
                    entries[key] = weight, reading
    for key, entry in list(entries.items()):
        entries.setdefault(key.translate(simplified), entry)
    # Keep phrases only when they help resolve a character with multiple readings.
    words = {key: value for key, (_, value) in entries.items()}
    write("jyutping.z", {k: v for k, v in words.items()
                         if len(k) == 1 or v != " ".join(words.get(c, "") for c in k)})


if __name__ == "__main__":
    DEST.mkdir(parents=True, exist_ok=True)
    japanese()
    cantonese()
