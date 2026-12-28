"""Migrate one installed 0.3.x desktop and its stable commands to a portable app."""
import argparse
import json
import os
from pathlib import Path
import shutil
import sys
import tempfile
import time
import uuid

sys.path.insert(0, str(Path(__file__).resolve().parent))
import update as u


def fingerprint(home):
    # Compare durable identities and vocabulary, without writing native text to logs.
    with u.local_db(home) as db:
        db.execute("BEGIN")
        data = {}
        for name in ("facts", "live", "sessions", "turns", "exposures", "deliveries", "aliases",
                     "forgotten", "handoffs", "body_keys", "provenance", "counters", "lexemes"):
            rows = sorted(db.execute("SELECT * FROM " + name), key=repr)
            data[name] = (len(rows), u.hashlib.sha256(repr(rows).encode()).hexdigest())
        return data


def link(p, target):
    if os.path.lexists(p):
        raise FileExistsError(p)
    p.symlink_to(target, target_is_directory=target.is_dir())


def wait_for_exit(home):
    for _ in range(80):
        try:
            with u.lock(home / "server.lock"):
                return
        except BlockingIOError:
            time.sleep(0.05)
    raise u.UpdateError("旧服务未完全停止")


def migrate(bundle, key, *, before_enable=None):
    user = Path.home().resolve()
    app = user / "Applications" / u.NAME
    support = user / "Library/Application Support/MemoryBridge"
    home = support / "state"
    u.require(app.resolve() == app and app.is_dir(), "未找到用户目录中的正式面板")
    u.require(not os.path.lexists(support), "发现已有共享数据，停止重复迁移")
    u.require(u.info(app)["CFBundleIdentifier"] == u.ID and
              u.info(app)["CFBundleShortVersionString"].startswith("0.3."), "需要已接入的 0.3.x")
    u.run(["/usr/bin/codesign", "--verify", "--deep", "--strict", app])
    u.validate_bundle(bundle, "0.4.0", key)
    settings = u.read(app / "Contents/Resources/Bridge.json")
    root, old = Path(settings["root"]), Path(settings["home"])
    u.require(old.resolve() == old and root.resolve() == root and old.is_relative_to(root)
              and root.is_relative_to(user) and not settings.get("offline"), "原版路径不正确")
    u.secure_dir(old)
    def prior(action):
        return json.loads(u.run([u.PYTHON, "-IB", root / "scripts/desktop.py",
                                 "--home", old, action], timeout=35))
    status = prior("status")
    u.require(all(status[k] for k in ("running", "enabled", "synced", "managed", "codex", "dsh"))
              and status["healthy"] == status["sources"], "先确认原服务和所有记忆来源正常")
    endpoints = [user / ".codex/hooks.json", user / ".codex/config.toml",
                 user / ".dsh/profiles/desktop/cordis.patch.yml",
                 user / ".dsh/profiles/desktop/memorybridge.desktop.mjs"]
    preserved = {p: u.digest(p) for p in endpoints if p.exists()}
    binding = (old / "desktop.json").read_bytes()
    keep = {f.name: u.digest(f) for f in old.iterdir() if f.name in (
        "config.json", "language.sqlite", "desktop-files.json", "deepseek-v4.json")}
    paths = ["bin/memorybridge", "adapters", "scripts/desktop.py", "scripts/pair.py"]
    for name in paths:
        f = root / name
        u.require(f.resolve() == f and f.exists() and (bundle / u.RUNTIME / name).exists(), "原有入口不完整")
    support.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    u.require(support.parent.resolve() == support.parent, "数据父目录无效")
    u.require(len({p.stat().st_dev for p in [old, app, bundle, support.parent]}) == 1,
              "迁移需要同一磁盘")
    support.mkdir(mode=0o700)
    save = support / "backups" / ("before-0.4.0-" + uuid.uuid4().hex[:10])
    save.mkdir(mode=0o700, parents=True)
    moved = []
    swapped = False
    meta = dict(settings, legacyRoot=str(root), legacyHome=str(old), home=str(home))
    del meta["root"]
    u.write(support / "Bridge.json", meta)
    u.archive_app(app, save / "app.zip")
    u.write(save / "original.json", dict(home=str(old), root=str(root), version="0.3.0",
            archive=u.digest(save / "app.zip"), paths=paths, files=keep))
    u.write(save / "enabled.json", binding)
    start = time.monotonic()
    try:
        u.require(not prior("pause")["enabled"], "暂停共享失败")
        wait_for_exit(old)
        base = fingerprint(old)
        u.snapshot(old, save / "state")
        u.write(save / "state/desktop.json", binding)
        u.require(fingerprint(save / "state") == base, "原始数据库备份不一致")
        u.write(save / "receipt.json", base)
        old.rename(home)
        link(old, home)
        u.swap(bundle, app)
        swapped = True
        for n in paths:
            f = root / n
            dest = save / "legacy" / n
            dest.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
            f.rename(dest)
            moved.append(n)
            link(f, app / u.RUNTIME / n)
        u.start(app, home)
        u.health(app, support, status, base["live"][0])
        u.require(fingerprint(home) == base, "迁移前后的事实、词表归属或去重回执有变化")
        for name, digest in keep.items():
            u.require(u.digest(home / name) == digest, "配置或词典变化")
        u.require(all(u.digest(p)==v for p,v in preserved.items()), "原有桌面定义有变化")
        u.require(json.loads(u.run([root / "bin/memorybridge", "--home", old, "ping"]))["reason"] == "ready",
                  "固定入口连接失败")
        if before_enable:
            before_enable()
        u.write(home / "desktop.json", binding)
        ready = u.desk(app,home,"status")
        u.require(all(ready[k] for k in ("managed","codex","dsh","synced","running","enabled")),
                  "新服务未就绪")
    except BaseException:
        if moved:
            u.stop(app,home)
        for n in reversed(moved):
            f = root / n
            if f.is_symlink() and f.readlink()==app/u.RUNTIME/n:
                f.unlink()
            (save / "legacy" / n).rename(f)
        if swapped:
            u.swap(bundle, app)
        if home.is_dir():
            if old.is_symlink() and old.readlink()==home:
                old.unlink()
            if (save / "state").is_dir():
                u.snapshot(save / "state", old)
            else:
                home.rename(old)
        rejected = support.with_name("MemoryBridge-recovery-" + uuid.uuid4().hex[:8])
        support.rename(rejected)
        prior("resume")
        raise
    print("Migration verified", round(time.monotonic()-start,3),"s",ready["facts"],"records",
          ready["healthy"],"healthy, rollback:",save)
    return save


def main():
    os.umask(0o077)
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--release", type=Path, required=True)
    parser.add_argument("--public-key", required=True)
    parser.add_argument("--verifier", type=Path, required=True)
    args=parser.parse_args()
    key=args.public_key
    d=args.release
    item=u.check_feed(args.verifier,key,d/"update.json",(d/"update.json.sig").read_text().strip())
    archive=d/item["asset"]
    u.require(item["version"]=="0.4.0" and u.regular(archive) and u.digest(archive)==item["sha256"],
              "迁移包校验失败")
    u.verify(args.verifier,key,item["signature"],archive)
    with tempfile.TemporaryDirectory(dir=Path.home()/"Applications",prefix=".mb-migrate-") as folder:
        new=Path(folder)/"incoming"
        u.unpack(archive,new)
        migrate(new,key)


if __name__=="__main__":
    main()
