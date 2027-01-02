#!/usr/bin/env python3
"""Install native programs, standalone Python and default models on the selected disk."""

from __future__ import annotations

import argparse
import ctypes.util
from functools import lru_cache
import hashlib
import json
import os
import platform
import re
import shlex
import shutil
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request
from pathlib import Path

SUPPORT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(Path(__file__).resolve().parent))
from install_shortcuts import create_shortcuts
from installation_state import directory_link, ensure_installation_idle, installation_lock, load_state, migrate_legacy_installation, remember_installation, replace_installation, signature, write_state

CAPABILITIES = {
    ("linux", "x86_64"): (True, True), ("linux", "aarch64"): (True, True),
    ("windows", "x86_64"): (True, True), ("windows", "aarch64"): (False, False),
    ("macos", "x86_64"): (False, False), ("macos", "aarch64"): (False, True),
}


class HTTPSRedirect(urllib.request.HTTPRedirectHandler):
    """下载跳转只允许 HTTPS，访问 CDN 时移除仓库凭据。"""

    def redirect_request(self, request, response, code, message, headers, url):
        if not url.startswith("https://"):
            raise RuntimeError("Download redirects must use HTTPS")
        redirected = super().redirect_request(request, response, code, message, headers, url)
        if redirected is not None:
            redirected.remove_header("Authorization")
        return redirected


def request(url: str, accept: str = "application/vnd.github+json"):
    headers = {"User-Agent": "K3-online-installer", "Accept": accept}
    req = urllib.request.Request(url, headers=headers)
    token = os.environ.get("GITHUB_TOKEN")
    if token and url.startswith("https://api.github.com/repos/"):
        if len(token) > 1024 or not re.fullmatch(r"[A-Za-z0-9_.-]+", token):
            raise ValueError("Invalid GITHUB_TOKEN format")
        req.add_unredirected_header("Authorization", "Bearer " + token)
    return urllib.request.build_opener(HTTPSRedirect()).open(req, timeout=60)


@lru_cache(maxsize=4)
def release_assets(endpoint: str) -> dict:
    with request(endpoint) as response:
        body = response.read(2 * 1024**2 + 1)
    if len(body) > 2 * 1024**2:
        raise ValueError("Release metadata exceeds the size limit")
    release = json.loads(body)
    if release.get("tag_name") != endpoint.rsplit("/", 1)[-1]:
        raise ValueError("Release version does not match the requested tag")
    return {entry["name"]: entry for entry in release["assets"]}


def fetch(name: str, destination: Path, base_url: str, assets: Path | None,
          maximum: int) -> None:
    if not re.fullmatch(r"[A-Za-z0-9_.-]+", name) or name in {".", ".."}:
        raise ValueError("Invalid release asset name")
    if assets:
        if (assets / name).stat().st_size > maximum:
            raise ValueError(f"Release asset exceeds the size limit: {name}")
        shutil.copyfile(assets / name, destination)
    else:
        try:
            response = request(base_url + "/" + name, "application/octet-stream")
        except urllib.error.HTTPError as error:
            # Public downloads need no API. Private repositories can use an existing token.
            if error.code != 404 or not os.environ.get("GITHUB_TOKEN"):
                raise
            location = re.fullmatch(r"https://github.com/([A-Za-z0-9_-]+/[A-Za-z0-9_.-]+)/releases/download/(v[0-9]+\.[0-9]+\.[0-9]+)", base_url)
            if not location:
                raise ValueError("Invalid release download URL") from error
            repo, tag = location.groups()
            api = f"https://api.github.com/repos/{repo}/releases"
            entry = release_assets(api + "/tags/" + tag).get(name)
            if not entry:
                raise ValueError(f"Release is missing asset: {name}")
            url = entry["url"]
            if not url.startswith(api + "/assets/"):
                raise ValueError("Invalid release asset URL")
            response = request(url, "application/octet-stream")
        with response:
            with destination.open("wb") as output:
                written = 0
                while chunk := response.read(min(1024**2, maximum - written + 1)):
                    written += len(chunk)
                    if written > maximum:
                        raise ValueError(f"Release asset exceeds the size limit: {name}")
                    output.write(chunk)


def download(name: str, destination: Path, base_url: str, assets: Path | None,
             expected: str | None = None, size: int | None = None) -> None:
    fetch(name + ".sha256", destination.with_name(destination.name + ".sha256"), base_url, assets, 4096)
    fields = destination.with_name(destination.name + ".sha256").read_text(encoding="ascii").split()
    if len(fields) != 2 or fields[1] != name or not re.fullmatch(r"[0-9a-f]{64}", fields[0]):
        raise ValueError(f"Invalid checksum file: {name}")
    if expected is not None and fields[0] != expected:
        raise ValueError(f"Manifest and checksum file do not match: {name}")
    fetch(name, destination, base_url, assets, size if size is not None else 2 * 1024**2)
    with destination.open("rb") as stream:
        actual = hashlib.file_digest(stream, "sha256").hexdigest()
    if actual != fields[0] or (size is not None and destination.stat().st_size != size):
        raise ValueError(f"Release asset integrity check failed: {name}")
    destination.with_name(destination.name + ".sha256").unlink()


def validate_manifest(manifest: dict, version: str, system: str, machine: str) -> None:
    gui, runtime = CAPABILITIES[system, machine]
    if (manifest.get("format"), manifest.get("version"), manifest.get("platform"),
            manifest.get("machine"), manifest.get("gui"), manifest.get("runtime")) != (
            1, version, system, machine, gui, runtime):
        raise ValueError("Release manifest version, platform, architecture or capabilities do not match")
    extension = ".exe" if system == "windows" else ""
    required = {"k3" + extension}
    if gui:
        required.add("k3-gui" + extension)
    if runtime:
        required.add("k3-separator" + extension)
    files = manifest.get("files", [])
    if len(files) != len(required) or {entry.get("path") for entry in files} != required:
        raise ValueError("Release manifest is missing required programs or contains unexpected paths")
    for entry in files:
        command = entry["path"].removesuffix(extension) if extension else entry["path"]
        if (entry.get("asset") != f"{command}-{system}-{machine}{extension}"
                or not isinstance(entry.get("size"), int) or not 0 < entry["size"] < 512 * 1024**2
                or not re.fullmatch(r"[0-9a-f]{64}", entry.get("sha256", ""))):
            raise ValueError("Invalid program file metadata")


def run(*args: str | Path, **kwargs) -> subprocess.CompletedProcess:
    return subprocess.run([str(arg) for arg in args], check=True, timeout=3600, **kwargs)


def check(root: Path, version: str, runtime: bool) -> None:
    extension = ".exe" if os.name == "nt" else ""
    binary = root / ("k3" + extension)
    environment = {name: value for name, value in os.environ.items()
                   if name not in {"GITHUB_TOKEN", "GH_TOKEN", "PYTHONHOME", "PYTHONPATH"}}
    actual = run(binary, "--version", text=True, capture_output=True, env=environment).stdout.strip()
    if actual != "k3 " + version:
        raise RuntimeError("Downloaded program version does not match the release manifest")
    run(binary, "--help", stdout=subprocess.DEVNULL, env=environment)
    if not runtime:
        return
    response = run(root / ("k3-separator" + extension), input='{"id":"install","method":"health"}\n',
                   text=True, encoding="utf-8", capture_output=True, env=environment)
    health = json.loads(response.stdout)
    status = health.get("result", {}).get("runtime", {})
    if not health.get("ok") or not all(status.get(key) for key in
                                       ("audio_separator_installed", "torch_installed", "ffmpeg")):
        raise RuntimeError("Separation runtime health check failed")
    python = root / ("runtime/python/python.exe" if os.name == "nt" else "runtime/python/bin/python3")
    run(python, "-I", SUPPORT / "scripts/check-runtime.py", root, env=environment)


def validate_legacy_installation(root: Path) -> str:
    if root.is_symlink() or not root.is_dir() or (root / "install-manifest.json").is_symlink():
        raise ValueError("Legacy update requires a real online installation directory")
    manifest = json.loads((root / "install-manifest.json").read_text(encoding="utf-8"))
    system = {"Linux": "linux", "Windows": "windows", "Darwin": "macos"}[platform.system()]
    native = platform.machine().lower()
    machine = {"amd64": "x86_64", "arm64": "aarch64"}.get(native, native)
    if not isinstance(manifest.get("version"), str) or not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", manifest["version"]):
        raise ValueError("Invalid legacy installation version")
    validate_manifest(manifest, manifest["version"], system, machine)
    for entry in manifest["files"]:
        path = root / entry["path"]
        if path.is_symlink() or signature(path) != {"sha256": entry["sha256"]}:
            raise ValueError("Legacy program files were changed; reinstall in a new directory")
    return manifest["version"]


def copy_maintenance_files(root: Path, system: str) -> None:
    extension = "ps1" if system == "windows" else "sh"
    for name in ("install", "update", "uninstall"):
        shutil.copy2(SUPPORT / f"{name}.{extension}", root)
        (root / f"{name}.{extension}").chmod(0o755)
    scripts = root / "scripts"
    scripts.mkdir()
    for name in ("installation_state.py", "uninstall-online.py", "install-online.py", "install_shortcuts.py"):
        shutil.copy2(SUPPORT / "scripts" / name, scripts / name)


def stage_programs(root: Path, manifest: dict, base: str, assets: Path | None) -> None:
    for entry in manifest["files"]:
        print(f"Downloading program: {entry['path']}", flush=True)
        destination = root / entry["path"]
        download(entry["asset"], destination, base, assets, entry["sha256"], entry["size"])
        destination.chmod(0o755)


def compatible_runtime(prefix: Path, state: dict, manifest: dict) -> bool:
    fingerprint = manifest.get("runtime_sha256")
    if not isinstance(fingerprint, str) or not re.fullmatch("[a-f0-9]{64}", fingerprint):
        return False
    path = prefix / "install-manifest.json"
    if signature(path) != state["files"].get(path.name):
        raise ValueError("The installed program manifest has been modified")
    installed = json.loads(path.read_text(encoding="utf-8"))
    if installed.get("version") != state["version"] or installed.get("runtime_sha256") != fingerprint:
        return False
    validate_manifest(installed, state["version"], manifest["platform"], manifest["machine"])
    # Check the small bundle index and the installed artifacts in place. Never
    # treat a missing model as a valid cache hit just because the versions match.
    bundle = prefix / "bundle-manifest.json"
    if not bundle.is_file() or signature(bundle) != state["files"].get(bundle.name):
        return False
    artifacts = json.loads(bundle.read_text(encoding="utf-8"))["artifacts"]
    for name, digest in artifacts.items():
        name = name.replace("\\", "/")
        if name.startswith("bin/"):
            name = "runtime/" + name
        expected = {"sha256": digest}
        if state["files"].get(name) != expected:
            return False
        if not (prefix / name).is_file() or signature(prefix / name) != expected:
            return False
    return bool(artifacts)


def prepare_upgrade(prefix: Path, repo: str, version: str, root: Path,
                    assets: Path | None = None) -> bool:
    """Prepare a program-only update, or request a full runtime upgrade."""
    state = load_state(prefix)
    if repo != state["repo"] or not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", version):
        raise ValueError("Invalid upgrade repository or version")
    if tuple(map(int, version.split("."))) <= tuple(map(int, state["version"].split("."))):
        raise ValueError("The selected release is not newer than this installation")
    system = {"Linux": "linux", "Windows": "windows"}[platform.system()]
    machine = {"amd64": "x86_64", "arm64": "aarch64"}.get(platform.machine().lower(), platform.machine().lower())
    base = f"https://github.com/{repo}/releases/download/v{version}"
    path = root / "install-manifest.json"
    download(f"k3-{system}-{machine}.json", path, base, assets)
    manifest = json.loads(path.read_text(encoding="utf-8"))
    validate_manifest(manifest, version, system, machine)
    if not compatible_runtime(prefix, state, manifest):
        return False
    stage_programs(root, manifest, base, assets)
    check(root, version, runtime=False)
    manifest["repo"] = repo
    path.write_text(json.dumps(manifest, indent=2), encoding="utf-8")
    write_state(root, repo, version)
    return True


def restart_gui(gui: Path) -> None:
    subprocess.Popen([gui], cwd=gui.parent, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL)


def gui_upgrade(prefix: Path, repo: str, version: str) -> None:
    """Stage while the GUI runs. Only an explicit handoff authorizes replacement."""
    if prefix.resolve() != SUPPORT or not (prefix / "installation-state.json").is_file():
        raise ValueError("Upgrade requires the current online installation")
    windows = os.name == "nt"
    gui = prefix / ("k3-gui.exe" if windows else "k3-gui")
    with tempfile.TemporaryDirectory(prefix=".k3-upgrade-", dir=prefix.parent) as directory:
        staged = Path(directory)
        previous = signature(prefix / "installation-state.json")
        programs_only = prepare_upgrade(prefix, repo, version, staged)
        print("READY" if programs_only else "FULL", flush=True)
        if sys.stdin.readline().strip() != "apply":
            return
        try:
            deadline = time.monotonic() + 30
            while True:
                try:
                    ensure_installation_idle(prefix)
                    break
                except RuntimeError:
                    if time.monotonic() >= deadline:
                        raise
                    time.sleep(0.3)
            with installation_lock(prefix):
                ensure_installation_idle(prefix)
                if signature(prefix / "installation-state.json") != previous:
                    raise RuntimeError("The installation changed during download")
                if programs_only:
                    replace_installation(prefix, staged, programs_only=True)
            if not programs_only:
                # The full installer must run outside the Python tree it replaces.
                if windows:
                    command = ["powershell.exe", "-NoProfile", "-ExecutionPolicy", "Bypass",
                               "-File", prefix / "update.ps1", "-Version", "v" + version,
                               "-Repo", repo, "-Yes", "-RestartGui"]
                else:
                    command = ["bash", prefix / "update.sh", "--restart-gui", "--version",
                               "v" + version, "--repo", repo, "--yes"]
                subprocess.Popen(command, cwd=prefix.parent, stdin=subprocess.DEVNULL, stdout=sys.stderr)
                return
        except Exception as error:
            print(f"Upgrade failed: {error}", file=sys.stderr, flush=True)
            os.environ["K3_UPGRADE_FAILED"] = "1"
        restart_gui(gui)


def install(prefix: Path, repo: str, uv: Path, assets: Path | None,
            cache: Path | None = None, desktop_shortcut: bool = False,
            update: bool = False, management_python: Path | None = None) -> None:
    if not re.fullmatch(r"[A-Za-z0-9_-]+/[A-Za-z0-9_.-]+", repo):
        raise ValueError("Release repository must use owner/repo format")
    legacy = update and not (prefix / "installation-state.json").exists()
    if update:
        ensure_installation_idle(prefix)
        if legacy:
            previous_version = validate_legacy_installation(prefix)
        else:
            previous_version = load_state(prefix)["version"]
    elif prefix.is_symlink() or (prefix.exists() and (not prefix.is_dir() or any(prefix.iterdir()))):
        raise ValueError("Installation directory must be absent or empty; existing files cannot be overwritten")
    prefix = prefix.absolute()
    prefix.parent.mkdir(parents=True, exist_ok=True)
    system = {"Linux": "linux", "Windows": "windows", "Darwin": "macos"}[platform.system()]
    native_machine = platform.machine().lower()
    machine = {"amd64": "x86_64", "arm64": "aarch64"}.get(native_machine, native_machine)
    gui, runtime = CAPABILITIES[system, machine]
    if system == "linux":
        missing = [name for name in ("asound", "fontconfig", "EGL", "GL")
                   if not ctypes.util.find_library(name)]
        if missing:
            raise RuntimeError("Missing system libraries: " + ", ".join(missing)
                               + ". On Ubuntu 24.04, install libasound2t64 libfontconfig1 "
                               "libxkbcommon-x11-0 libegl1 libgl1-mesa-dri")
        if not ctypes.util.find_library("xkbcommon-x11"):
            print("Note: the X11 GUI also requires libxkbcommon-x11-0. Wayland and CLI installation can continue.", flush=True)
    minimum = (12 * 1024**3 if runtime else 128 * 1024**2)
    if shutil.disk_usage(prefix.parent).free < minimum:
        raise RuntimeError("Insufficient free space on the selected disk")
    version = json.loads((SUPPORT / "online-version.json").read_text())["version"]
    if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", version):
        raise ValueError("Invalid release version")
    if update and tuple(map(int, version.split("."))) < tuple(map(int, previous_version.split("."))):
        raise ValueError("Requested release is older than the installed version; refusing to downgrade")
    base = f"https://github.com/{repo}/releases/download/v{version}"
    with tempfile.TemporaryDirectory(prefix=".k3-install-", dir=prefix.parent) as directory:
        work = Path(directory)
        root = work / "K3"
        root.mkdir()
        manifest_path = work / "manifest.json"
        download(f"k3-{system}-{machine}.json", manifest_path, base, assets)
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        validate_manifest(manifest, version, system, machine)
        stage_programs(root, manifest, base, assets)
        shutil.copytree(SUPPORT / "docs", root / "docs")
        shutil.copy2(SUPPORT / "LICENSE", root / "LICENSE")
        if gui:
            licenses = root / "licenses"
            licenses.mkdir()
            shutil.copy2(SUPPORT / "crates/k3-gui/assets/fonts/OFL.txt", licenses / "SourceHanSansCN-OFL.txt")
            shutil.copy2(SUPPORT / "crates/k3-gui/assets/licenses/LicenseRef-Slint-Royalty-free-2.0.md", licenses)
            for notice in (SUPPORT / "crates/k3-gui/assets/readings").glob("*.txt"):
                shutil.copy2(notice, licenses)
            shutil.copy2(SUPPORT / "crates/k3-gui/assets/k3.svg", root / "k3.svg")
        if runtime:
            print("Preparing standalone Python, hardware-compatible separation dependencies, FFmpeg and default models", flush=True)
            dependency_cache = prefix.parent / ".k3-download-cache"
            if directory_link(dependency_cache):
                raise RuntimeError("Dependency cache must not be a directory link")
            dependency_cache.mkdir(exist_ok=True)
            environment = dict(os.environ, PATH=str(uv.parent) + os.pathsep + os.environ.get("PATH", ""),
                               UV_CACHE_DIR=str(dependency_cache), UV_NO_CONFIG="1",
                               TMPDIR=str(work / "tmp"), TMP=str(work / "tmp"), TEMP=str(work / "tmp"),
                               PYTHONUTF8="1", PYTHONNOUSERSITE="1")
            for credential in ("GITHUB_TOKEN", "GH_TOKEN"):
                environment.pop(credential, None)
            (work / "tmp").mkdir()
            args = [sys.executable, "-I", SUPPORT / "scripts/build-runtime.py", "--output", root / "runtime",
                    "--backend", "auto"]
            if update and cache is None:
                installed_models = prefix / "models"
                if installed_models.is_dir() and not directory_link(installed_models):
                    cache = installed_models
            if cache:
                args += ["--model-cache", cache]
            run(*args, env=environment)
            for name in ("models", "bundle-manifest.json", "requirements-resolved.txt"):
                shutil.move(root / "runtime" / name, root / name)
            batch = "separate.ps1" if system == "windows" else "separate.sh"
            if system != "macos":
                shutil.copy2(SUPPORT / batch, root / batch)
                (root / batch).chmod(0o755)
        if not runtime and management_python:
            shutil.copytree(management_python, root / "runtime/python", symlinks=True)
        copy_maintenance_files(root, system)
        print("Checking program startup, separation runtime and offline model loading", flush=True)
        check(root, version, runtime)
        manifest["repo"] = repo
        (root / "install-manifest.json").write_text(json.dumps(manifest, ensure_ascii=False, indent=2),
                                                    encoding="utf-8")
        if update:
            shortcuts = prefix / "shortcuts.json"
            if shortcuts.exists():
                shutil.copy2(shortcuts, root / shortcuts.name)
            write_state(root, repo, version)
            with installation_lock(prefix):
                ensure_installation_idle(prefix)
                if legacy:
                    validate_legacy_installation(prefix)
                    backup = migrate_legacy_installation(prefix, root)
                    print(f"Previous installation preserved in: {backup}", flush=True)
                else:
                    replace_installation(prefix, root)
        else:
            write_state(root, repo, version)
            if prefix.exists():
                prefix.rmdir()
            root.rename(prefix)
    if gui and (not update or not (prefix / "shortcuts.json").exists()):
        try:
            shortcuts = create_shortcuts(prefix, system, desktop_shortcut)
            (prefix / "shortcuts.json").write_text(json.dumps(shortcuts, indent=2), encoding="utf-8")
            state = load_state(prefix)
            state["files"]["shortcuts.json"] = signature(prefix / "shortcuts.json")
            (prefix / "installation-state.json").write_text(json.dumps(state, indent=2), encoding="utf-8")
        except (OSError, subprocess.SubprocessError) as error:
            print(f"Installation succeeded, but shortcuts could not be created: {error}", file=sys.stderr)
    remember_installation(prefix)
    print(f"Installation complete: {prefix}", flush=True)
    command = str(prefix / ('k3.exe' if system == 'windows' else 'k3'))
    command = "& '" + command.replace("'", "''") + "'" if system == "windows" else shlex.quote(command)
    print(f"CLI: {command} --help", flush=True)
    if gui:
        print(f"GUI: {prefix / ('k3-gui.exe' if system == 'windows' else 'k3-gui')}", flush=True)


if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8")
    sys.stderr.reconfigure(encoding="utf-8")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--prefix", type=Path, required=True)
    parser.add_argument("--repo", required=True)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--uv", type=Path)
    mode.add_argument("--gui-upgrade", metavar="VERSION", help="Prepare an online GUI upgrade")
    parser.add_argument("--assets-dir", type=Path, help="Use local platform release assets with checksum verification")
    parser.add_argument("--model-cache", type=Path, help="Reuse downloaded models with integrity checks")
    parser.add_argument("--desktop-shortcut", action="store_true", help="Create a desktop shortcut on GUI platforms")
    parser.add_argument("--update", action="store_true", help="Replace a registered online installation after verification")
    parser.add_argument("--management-python", type=Path, help="Standalone bootstrap Python to retain for CLI maintenance")
    args = parser.parse_args()
    try:
        if args.gui_upgrade is not None:
            gui_upgrade(args.prefix, args.repo, args.gui_upgrade)
        else:
            install(args.prefix, args.repo, args.uv, args.assets_dir, args.model_cache, args.desktop_shortcut,
                    args.update, args.management_python)
    except (OSError, ValueError, RuntimeError, subprocess.SubprocessError) as error:
        print(f"Installation failed: {error}", file=sys.stderr)
        sys.exit(1)
