"""Build a per-user, ad-hoc signed macOS control panel. Does not touch either host."""

import argparse
import json
import os
import platform
import plistlib
from pathlib import Path
import re
import shutil
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]


def run(*argv):
    subprocess.run(argv, cwd=ROOT, check=True)


def main():
    os.umask(0o077)
    parser = argparse.ArgumentParser()
    parser.add_argument("--home", type=Path, required=True)
    parser.add_argument("--name", default="")
    parser.add_argument("--dest", type=Path, default=ROOT / "target/MemoryBridge.app")
    parser.add_argument("--samples", type=Path)
    parser.add_argument("--compiled", type=Path)
    args = parser.parse_args()
    if platform.system() != "Darwin":
        raise SystemExit("requires macOS")
    home = args.home.resolve(strict=True)
    config = json.loads((home / "config.json").read_text())
    if len(config["projects"]) != 1 or home.stat().st_mode & 0o077:
        raise SystemExit("choose a private single-project home")
    title = args.name or config["projects"][0]["id"]
    target = ROOT / "target"
    target.mkdir(exist_ok=True)
    dest = args.dest.absolute()
    if dest.is_symlink() or dest.exists() or dest.suffix != ".app":
        raise SystemExit("choose a new application destination")
    samples = json.loads(args.samples.read_text()) if args.samples else {}
    if not isinstance(samples, dict) or not all(
        k in ("codex", "dsh") and isinstance(v, str) and len(v) <= 300
        for k, v in samples.items()
    ):
        raise SystemExit("invalid samples")
    version = subprocess.check_output(
        [
            str(
                next(
                    x
                    for x in [
                        ROOT / "target/release/memorybridge",
                        ROOT / "bin/memorybridge",
                    ]
                    if x.is_file()
                )
            ),
            "--version",
        ],
        text=True,
    ).split()[1]
    if not re.fullmatch(r"\d+\.\d+\.\d+", version):
        raise SystemExit("invalid version")
    with tempfile.TemporaryDirectory(dir=dest.parent, prefix=".mb-panel-") as folder:
        tmp = Path(folder)
        app = tmp / "MemoryBridge.app"
        resources = app / "Contents/Resources"
        exe = app / "Contents/MacOS/MemoryBridge"
        resources.mkdir(parents=True)
        exe.parent.mkdir()
        if args.compiled:
            shutil.copy2(args.compiled, exe)
        else:
            run(
                "/usr/bin/xcrun",
                "swiftc",
                "-swift-version",
                "5",
                "-parse-as-library",
                "-module-cache-path",
                target / "SwiftModules",
                "-O",
                *sorted((ROOT / "macos").glob("*.swift")),
                "-o",
                exe,
            )
        (resources / "Bridge.json").write_text(
            json.dumps(
                dict(root=str(ROOT), home=str(home), title=title, samples=samples),
                ensure_ascii=False,
            )
        )
        info = dict(
            CFBundleName="MemoryBridge",
            CFBundleDisplayName="MemoryBridge",
            CFBundleIdentifier="local.memorybridge.panel",
            CFBundleExecutable="MemoryBridge",
            CFBundlePackageType="APPL",
            CFBundleInfoDictionaryVersion="6.0",
            CFBundleIconFile="Bridge",
            CFBundleVersion=version,
            CFBundleShortVersionString=version,
            LSMinimumSystemVersion="14.0",
            NSHighResolutionCapable=True,
            NSPrincipalClass="NSApplication",
            CFBundleDevelopmentRegion="zh_CN",
            CFBundleLocalizations=["zh_CN", "en"],
        )
        (app / "Contents/Info.plist").write_bytes(plistlib.dumps(info))
        icons = tmp / "Bridge.iconset"
        icons.mkdir()
        run(exe, "--icons", icons)
        run("/usr/bin/iconutil", "-c", "icns", "-o", resources / "Bridge.icns", icons)
        run("/usr/bin/codesign", "--force", "--sign", "-", app)
        run("/usr/bin/codesign", "--verify", "--strict", app)
        run("/usr/bin/plutil", "-lint", app / "Contents/Info.plist")
        run(exe, "--smoke")
        if dest.exists() or dest.is_symlink():
            raise SystemExit("destination changed")
        app.rename(dest)
    print(dest)


if __name__ == "__main__":
    main()
