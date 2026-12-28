"""Produce a signed, source-free macOS update feed from a portable application."""

import argparse
import base64
import hashlib
import json
import os
import plistlib
import re
import stat
import subprocess
import tempfile
import zipfile
from pathlib import Path

PLATFORM = "macos-arm64"
# Match the installed updater's version, download and extraction limits.
VERSION = re.compile(r"(?:0|[1-9][0-9]{0,7})(?:\.(?:0|[1-9][0-9]{0,7})){2}")
MAX_ZIP = 64 * 1024 * 1024
MAX_CONTENTS = 160 * 1024 * 1024
RUNTIME = "Contents/Resources/runtime/"
EXECUTABLES = {
    "Contents/MacOS/MemoryBridge",
    "Contents/MacOS/UpdateVerifier",
    RUNTIME + "bin/memorybridge",
}
REQUIRED = EXECUTABLES | {
    "Contents/Info.plist",
    "Contents/_CodeSignature/CodeResources",
    RUNTIME + "scripts/update.py",
    RUNTIME + "scripts/desktop.py",
    RUNTIME + "scripts/pair.py",
    RUNTIME + "adapters/bridge.mjs",
    RUNTIME + "adapters/dsh.mjs",
}
ALLOWED = REQUIRED | {
    "Contents/Resources/Bridge.icns",
    RUNTIME + "scripts/language.py",
    RUNTIME + "adapters/cordis.patch.yml",
    RUNTIME + "adapters/package.json",
    RUNTIME + "adapters/openclaw.mjs",
    RUNTIME + "adapters/openclaw-handler.mjs",
    RUNTIME + "adapters/openclaw.plugin.json",
    RUNTIME + "adapters/hermes/plugin.yaml",
    RUNTIME + "adapters/hermes/__init__.py",
}


def inputs(app):
    if app.name != "MemoryBridge.app" or app.is_symlink() or not app.is_dir():
        raise ValueError("expected a regular MemoryBridge.app directory")
    files = {}
    for path in app.rglob("*"):
        mode = path.lstat().st_mode
        if stat.S_ISDIR(mode):
            continue
        name = path.relative_to(app).as_posix()
        if not stat.S_ISREG(mode) or path.stat().st_nlink != 1:
            raise ValueError("non-regular or linked file in bundle")
        if path.name == ".DS_Store":
            continue
        if name not in ALLOWED or mode & 0o7000:
            raise ValueError("unexpected bundle file or permissions")
        if name in EXECUTABLES and not mode & stat.S_IXUSR:
            raise ValueError("missing application executable permission")
        files[name] = path
    if not REQUIRED.issubset(files):
        raise ValueError("incomplete application")
    if sum(p.stat().st_size for p in files.values()) > MAX_CONTENTS:
        raise ValueError("application exceeds the updater extraction limit")
    return files


def metadata(files):
    info = plistlib.loads(files["Contents/Info.plist"].read_bytes())
    version = info.get("CFBundleShortVersionString", "")
    public = info.get("SUPublicEDKey", "")
    if (
        info.get("CFBundleIdentifier") != "local.memorybridge.panel"
        or info.get("CFBundleExecutable") != "MemoryBridge"
        or info.get("CFBundleVersion") != version
        or not VERSION.fullmatch(version)
        or len(base64.b64decode(public, validate=True)) != 32
    ):
        raise ValueError("invalid release identity, version or public key")
    return version, public


def sign(path, key, tool, verifier, public):
    initial = hashlib.sha256(path.read_bytes()).digest()
    result = subprocess.run(
        [tool, "-p", "--ed-key-file", key, "--disable-signing-warning", path],
        capture_output=True,
        timeout=60,
    )
    if result.returncode:
        raise ValueError("Sparkle signing failed")
    signature = result.stdout.strip().decode("ascii")
    if (
        len(base64.b64decode(signature, validate=True)) != 64
        or initial != hashlib.sha256(path.read_bytes()).digest()
    ):
        raise ValueError("invalid signature or payload changed by signer")
    subprocess.run([verifier, "verify", public, signature, path], check=True, timeout=60)
    return signature


def build(app, key, tool, output, notes):
    if not key.is_file() or key.is_symlink() or key.stat().st_mode & 0o077:
        raise ValueError("use a private signing key file, mode 0600")
    if key.resolve().is_relative_to(app.resolve()) or output.resolve().is_relative_to(
        app.resolve()
    ):
        raise ValueError("keep signing materials and update artifacts outside the bundle")
    if len(notes) > 2048 or "\x00" in notes:
        raise ValueError("invalid release notes")
    files = inputs(app)
    version, public = metadata(files)
    subprocess.run(
        ["/usr/bin/codesign", "--verify", "--strict", "--deep", app], check=True
    )
    for name in EXECUTABLES:
        subprocess.run(
            ["/usr/bin/lipo", files[name], "-verify_arch", "arm64"], check=True
        )
    core = subprocess.run(
        [files[RUNTIME + "bin/memorybridge"], "--version"],
        check=True,
        capture_output=True,
        text=True,
        timeout=15,
    )
    if core.stdout.strip() != f"memorybridge {version}":
        raise ValueError("core version does not match bundle version")
    verifier = files["Contents/MacOS/UpdateVerifier"]
    asset = f"MemoryBridge-{version}-{PLATFORM}.zip"
    output.mkdir(mode=0o700, parents=True, exist_ok=True)
    names = [asset, "update.json.sig", "update.json"]
    if any(os.path.lexists(output / n) for n in names):
        raise ValueError("choose a new release output directory")
    with tempfile.TemporaryDirectory(dir=output, prefix=".release-") as folder:
        stage = Path(folder)
        archive = stage / asset
        with zipfile.ZipFile(archive, "x", compression=zipfile.ZIP_DEFLATED) as package:
            for name, path in sorted(files.items()):
                package.write(path, app.name + "/" + name)
        if archive.stat().st_size > MAX_ZIP:
            raise ValueError("archive exceeds the updater download limit")
        if sum(item.file_size for item in package.infolist()) > MAX_CONTENTS:
            raise ValueError("archive exceeds the updater extraction limit")
        manifest = {
            "schema": 1,
            "version": version,
            "platform": PLATFORM,
            "asset": asset,
            "size": archive.stat().st_size,
            "sha256": hashlib.sha256(archive.read_bytes()).hexdigest(),
            "signature": sign(archive, key, tool, verifier, public),
            "notes": notes,
        }
        feed = stage / "update.json"
        feed.write_text(json.dumps(manifest, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
        signature = sign(feed, key, tool, verifier, public)
        (stage / "update.json.sig").write_text(signature + "\n", encoding="ascii")
        for name in names:
            os.link(stage / name, output / name)
    print(asset, manifest["size"], manifest["sha256"])


def main():
    os.umask(0o077)
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--app", type=Path, required=True)
    parser.add_argument("--key-file", type=Path, required=True)
    parser.add_argument("--sign-tool", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--notes", default="")
    args = parser.parse_args()
    try:
        build(args.app, args.key_file, args.sign_tool, args.output, args.notes)
    except (ValueError, OSError, subprocess.SubprocessError, plistlib.InvalidFileException) as exc:
        parser.error(str(exc))


if __name__ == "__main__":
    main()
