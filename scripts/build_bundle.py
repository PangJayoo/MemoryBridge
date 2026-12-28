"""Build a relocatable MemoryBridge application without loading host profiles."""
import argparse
import base64
import os
from pathlib import Path
import plistlib
import re
import shutil
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]
RUNTIME_FILES = """
scripts/desktop.py scripts/pair.py scripts/language.py scripts/update.py
adapters/bridge.mjs adapters/dsh.mjs adapters/openclaw.mjs
adapters/openclaw-handler.mjs adapters/cordis.patch.yml adapters/package.json
adapters/hermes/__init__.py adapters/hermes/plugin.yaml adapters/openclaw.plugin.json
""".split()


def run(*cmd):
    subprocess.run(cmd, check=True, cwd=ROOT)


def main():
    os.umask(0o077)
    p = argparse.ArgumentParser()
    p.add_argument("--public-key", required=True)
    p.add_argument("--dest", type=Path, required=True)
    p.add_argument("--binary", type=Path, default=ROOT / "target/release/memorybridge")
    p.add_argument("--identity", default="-")
    a = p.parse_args()
    if len(base64.b64decode(a.public_key, validate=True)) != 32:
        p.error("invalid Ed25519 public key")
    dest = a.dest.absolute()
    if dest.name != "MemoryBridge.app" or dest.exists() or dest.is_symlink():
        p.error("choose a new MemoryBridge.app destination")
    core = a.binary.resolve(strict=True)
    version = subprocess.check_output([core, "--version"], text=True).strip().split()[-1]
    if not re.fullmatch(r"\d+\.\d+\.\d+", version):
        p.error("expected an x.y.z version")
    dest.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=dest.parent, prefix=".build-") as w:
        tmp = Path(w)
        contents = tmp / dest.name / "Contents"
        mac = contents / "MacOS"
        resources = contents / "Resources"
        runtime = resources / "runtime"
        mac.mkdir(parents=True)
        (runtime / "bin").mkdir(parents=True)
        cli = runtime / "bin/memorybridge"
        shutil.copyfile(core, cli)
        cli.chmod(0o755)
        for rel in RUNTIME_FILES:
            f = ROOT / rel
            if not f.is_file() or f.resolve() != f:
                raise ValueError("missing or linked runtime source")
            (runtime / rel).parent.mkdir(exist_ok=True, parents=True)
            shutil.copyfile(f, runtime / rel)
        modules = ROOT / "target/SwiftModules"
        modules.mkdir(parents=True, exist_ok=True)
        compiler = ["/usr/bin/xcrun", "swiftc", "-swift-version", "5", "-O",
                    "-target", "arm64-apple-macos14.0", "-module-cache-path", modules,
                    "-file-prefix-map", str(ROOT) + "=/source"]
        run(*compiler, ROOT / "tools/UpdateVerifier.swift", "-o", mac / "UpdateVerifier")
        run(*compiler, "-parse-as-library", *sorted((ROOT / "macos").glob("*.swift")),
            "-o", mac / "MemoryBridge")
        icons = tmp / "Bridge.iconset"
        icons.mkdir()
        run(mac / "MemoryBridge", "--icons", icons)
        run("/usr/bin/iconutil", "-c", "icns", "-o", resources / "Bridge.icns", icons)
        info = dict(CFBundleName="MemoryBridge", CFBundleDisplayName="MemoryBridge",
                    CFBundleIdentifier="local.memorybridge.panel", CFBundleExecutable="MemoryBridge",
                    CFBundlePackageType="APPL", CFBundleInfoDictionaryVersion="6.0",
                    CFBundleIconFile="Bridge", CFBundleVersion=version,
                    CFBundleShortVersionString=version, LSMinimumSystemVersion="14.0",
                    NSHighResolutionCapable=True, NSPrincipalClass="NSApplication",
                    CFBundleDevelopmentRegion="zh_CN", CFBundleLocalizations=["zh_CN", "en"],
                    SUPublicEDKey=a.public_key)
        (contents / "Info.plist").write_bytes(plistlib.dumps(info))
        for f in (cli, mac / "UpdateVerifier", contents.parent):
            if a.identity != "-" or f != cli:
                run("/usr/bin/codesign", "--force", "--sign", a.identity,
                    *(["--timestamp", "--options", "runtime"] if a.identity != "-" else []), f)
        run("/usr/bin/codesign", "--verify", "--deep", "--strict", contents.parent)
        run("/usr/bin/plutil", "-lint", contents / "Info.plist")
        if dest.exists() or dest.is_symlink():
            raise FileExistsError(dest)
        contents.parent.rename(dest)
    print(dest)


if __name__ == "__main__":
    main()
