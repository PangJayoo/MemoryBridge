"""Signed per-user updates for the installed macOS bundle. No host data is sent."""
import argparse
import base64
import contextlib
import ctypes
import fcntl
import hashlib
from itertools import zip_longest
import json
import os
from pathlib import Path, PurePosixPath
import platform
import plistlib
import re
import shutil
import sqlite3
import stat
import subprocess
import sys
import tempfile
import time
import uuid
import zipfile

BASE = "https://github.com/PangJayoo/MemoryBridge/releases"
ID = "local.memorybridge.panel"
NAME = "MemoryBridge.app"
RUNTIME = "Contents/Resources/runtime"
BUDGET = 64 * 1024 * 1024
DAY = 86400
IDLE = 300
DEFAULTS = {"autoCheck": True, "autoDownload": True, "autoInstall": False}
PYTHON = "/usr/bin/python3"


class UpdateError(Exception):
    pass


class NoRelease(UpdateError):
    pass


def require(condition, message):
    if not condition:
        raise UpdateError(message)


def number(v):
    require(isinstance(v, str) and re.fullmatch(r"(?:0|[1-9]\d{0,7})(?:\.(?:0|[1-9]\d{0,7})){2}", v, re.ASCII), "版本格式无效")
    return tuple(map(int, v.split(".")))


def regular(p):
    return not p.is_symlink() and p.is_file() and p.stat().st_nlink == 1


def secure_dir(p):
    require(p.is_dir() and p.resolve() == p and p.stat().st_uid == os.getuid()
            and not p.stat().st_mode & 0o077, "更新目录需要本机用户专用权限")


def digest(p):
    return hashlib.sha256(p.read_bytes()).hexdigest()


def read(p, fallback=None):
    if not p.exists() and fallback is not None:
        return fallback
    require(regular(p) and p.stat().st_size <= 1024 * 1024, "本地状态文件异常")
    return json.loads(p.read_bytes())


def write(p, obj):
    raw = obj if isinstance(obj, bytes) else (json.dumps(obj, ensure_ascii=False, indent=2) + "\n").encode()
    with tempfile.NamedTemporaryFile(dir=p.parent, delete=False) as f:
        f.write(raw)
        f.flush()
        os.fsync(f.fileno())
    os.replace(f.name, p)


@contextlib.contextmanager
def lock(p, wait=False):
    descriptor = os.open(p, os.O_CREAT | os.O_RDWR | os.O_NOFOLLOW, 0o600)
    with os.fdopen(descriptor, "r+b") as f:
        require(regular(p), "锁文件无效")
        fcntl.flock(f, fcntl.LOCK_EX | (0 if wait else fcntl.LOCK_NB))
        yield


def info(app):
    return plistlib.loads((app / "Contents/Info.plist").read_bytes())


def swap(first, second):
    # macOS RENAME_SWAP exchanges directories in one operation on the same volume.
    lib = ctypes.CDLL(None, use_errno=True)
    if lib.renamex_np(os.fsencode(first), os.fsencode(second), 2) != 0:
        raise OSError(ctypes.get_errno(), "无法原子切换本机版本")


def unpack(archive, target):
    require(not os.path.lexists(target), "目标目录已存在")
    total = 0
    with zipfile.ZipFile(archive) as z:
        require(1 <= len(z.infolist()) <= 512, "更新包文件数异常")
        for m in z.infolist():
            path = PurePosixPath(m.filename)
            mode = m.external_attr >> 16
            total += m.file_size
            require(path.parts[:2] == (NAME, "Contents") and ".." not in path.parts
                    and str(path) == m.filename and "\\" not in m.filename
                    and stat.S_ISREG(mode) and total <= 160 * 1024 * 1024, "更新包路径或类型异常")
            dest = target.joinpath(*path.parts[1:])
            dest.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
            with z.open(m) as src, dest.open("xb") as out:
                shutil.copyfileobj(src, out)
            dest.chmod(0o755 if mode & 0o100 else 0o600)


def archive_app(app, destination):
    with zipfile.ZipFile(destination, "x", compression=zipfile.ZIP_DEFLATED) as z:
        for p in sorted(app.rglob("*")):
            require(not p.is_symlink(), "当前应用含链接，已暂停升级")
            if p.is_file():
                z.write(p, NAME + "/" + p.relative_to(app).as_posix())


def fetch(url, dest, limit):
    # Only fixed public release paths. No credentials, request body, or custom curl config.
    require(url.startswith(BASE + "/"), "更新地址异常")
    result = subprocess.run(
        ["/usr/bin/curl", "-q", "--silent", "--fail", "--location", "--proto", "=https",
         "--proto-redir", "=https", "--max-redirs", "5", "--max-filesize", str(limit),
         "--connect-timeout", "7", "--max-time", "45" if limit > 65536 else "12",
         "--output", dest, "--write-out", "%{http_code}", url],
        stdin=subprocess.DEVNULL, capture_output=True, timeout=50,
        env={"PATH": "/usr/bin:/bin", "LANG": "en_US.UTF-8"})
    if result.stdout == b"404" and url.endswith("/latest/download/update.json"):
        raise NoRelease("发布源尚无正式更新包，当前版本仍可使用。")
    require(result.returncode == 0 and result.stdout == b"200" and regular(dest)
            and 0 < dest.stat().st_size <= limit, "更新源暂时不可用，请稍后再试。")


def verify(verifier, key, sig, payload):
    require(isinstance(sig, str) and len(sig) == 88, "更新签名格式错误")
    r = subprocess.run([verifier, "verify", key, sig, payload], stdin=subprocess.DEVNULL,
                       capture_output=True, timeout=20)
    require(r.returncode == 0, "更新签名验证失败，已拒绝安装。")


def check_feed(verifier, key, raw, signature):
    verify(verifier, key, signature, raw)
    m = read(raw)
    v = m.get("version")
    number(v)
    require(m.get("schema") == 1 and m.get("platform") == "macos-arm64"
            and platform.machine() == "arm64" and m.get("asset") == f"MemoryBridge-{v}-macos-arm64.zip"
            and type(m.get("size")) is int and 0 < m["size"] <= BUDGET
            and re.fullmatch("[0-9a-f]{64}", m.get("sha256", ""))
            and isinstance(m.get("notes"), str) and len(m["notes"]) <= 4000, "更新包与此设备不兼容")
    return m


def validate_bundle(app, version, key):
    require(app.is_dir() and app.resolve() == app, "应用位置无效")
    run(["/usr/bin/codesign", "--verify", "--strict", "--deep", app])
    data = info(app)
    require(data["CFBundleIdentifier"] == ID and data["CFBundleExecutable"] == "MemoryBridge"
            and data["CFBundleShortVersionString"] == data["CFBundleVersion"] == version
            and data["SUPublicEDKey"] == key, "应用标识、版本或签名公钥不符")
    require(run([app / RUNTIME / "bin/memorybridge", "--version"]).strip() == f"memorybridge {version}",
            "核心版本与面板不一致")


def run(cmd, timeout=15, env=None):
    return subprocess.run(cmd, check=True, timeout=timeout, stdin=subprocess.DEVNULL,
                          capture_output=True, env=env, text=True).stdout


@contextlib.contextmanager
def local_db(home):
    path = home / "state.sqlite"
    require(regular(path), "缺少本机索引")
    for suffix in ("-wal", "-shm", "-journal"):
        aux = home / (path.name + suffix)
        require(not os.path.lexists(aux) or regular(aux), "索引辅助文件异常")
    # Apple SQLite may need to create empty WAL sidecars even for a query-only reader.
    with contextlib.closing(sqlite3.connect(path.as_uri() + "?mode=rw", uri=True)) as c:
        c.execute("PRAGMA query_only=ON")
        yield c


def db_check(home):
    with local_db(home) as c:
        require(c.execute("PRAGMA quick_check").fetchone() == ("ok",)
                and not c.execute("PRAGMA foreign_key_check").fetchone(), "索引完整性检查失败")
        return c.execute("SELECT count(*) FROM live").fetchone()[0]


def continuity(saved, current):
    """Check the still-valid budget and deduplication records while hooks are frozen."""
    now = int(time.time())
    checks = (
        ("SELECT session,used,last_seen FROM sessions WHERE last_seen>=? ORDER BY session", now-30*DAY),
        ("SELECT session,turn,policy,prompt,refs,cost,at FROM turns WHERE at>=? ORDER BY session,turn", now-DAY),
        ("SELECT session,fact,version,turn FROM exposures JOIN sessions USING(session) "
         "WHERE last_seen>=? ORDER BY session,fact,version", now-30*DAY),
        ("SELECT project,agent,fact,last_seen FROM deliveries ORDER BY project,agent,fact", None),
    )
    with local_db(saved) as old, local_db(current) as new:
        old.execute("BEGIN")
        new.execute("BEGIN")
        for query, cutoff in checks:
            params = () if cutoff is None else (cutoff,)
            rows = zip_longest(old.execute(query, params), new.execute(query, params))
            require(all(a == b for a, b in rows), "会话预算或去重记录发生变化")
        identity = "SELECT project,source,oid,fact,version FROM live"
        present = set(new.execute(identity))
        require(all(row in present for row in old.execute(identity)), "原有共享记录标识发生变化")


def desk(app, home, action):
    return json.loads(run([PYTHON, "-IB", app / RUNTIME / "scripts/desktop.py",
                           "--home", home, action], timeout=35))


def stop(app, home):
    binary = app / RUNTIME / "bin/memorybridge"
    subprocess.run([binary, "--home", home, "stop"], timeout=4, capture_output=True)
    for _ in range(80):
        try:
            with lock(home / "server.lock"):
                return
        except BlockingIOError:
            time.sleep(0.05)
    raise UpdateError("共享服务仍在工作，稍后再试。")


def start(app, home):
    require(not (home / "service.log").is_symlink(), "服务日志路径异常")
    with (home / "service.log").open("ab") as log:
        process = subprocess.Popen([app / RUNTIME / "bin/memorybridge", "--home", home, "serve"],
                    cwd=home, stdout=subprocess.DEVNULL, stderr=log, stdin=subprocess.DEVNULL,
                    start_new_session=True, env={k: os.environ[k] for k in ("HOME","USER","LANG","PATH","TMPDIR")
                                                if k in os.environ})
    for _ in range(150):
        if process.poll() is not None:
            raise UpdateError("新版共享服务启动失败")
        try:
            if json.loads(run([app / RUNTIME / "bin/memorybridge", "--home", home, "ping"],
                              timeout=2)).get("reason") == "ready":
                return
        except (subprocess.SubprocessError, OSError, ValueError):
            pass
        time.sleep(0.08)
    raise UpdateError("等待服务就绪超时")


def health(app, support, prior, count):
    home = support / "state"
    now = desk(app, home, "status")
    for field in ("managed", "codex", "dsh"):
        require(not prior[field] or now[field], "桌面绑定检查失败")
    if prior["enabled"]:
        require(now["running"] and now["synced"] and now["healthy"] >= prior["healthy"]
                and now["facts"] >= count, "来源或完整记录未恢复")
    require(db_check(home) >= count, "原有记录数减少")
    env = dict(os.environ, MEMORYBRIDGE_SUPPORT=str(support))
    run([app / "Contents/MacOS/MemoryBridge", "--smoke"], timeout=12, env=env)


def snapshot(home, dest):
    secure_dir(home)
    dest.mkdir(mode=0o700)
    for p in home.iterdir():
        if p.name in ("mb.sock", "state.sqlite") or p.name.endswith((".lock", ".log", "-shm", "-wal", "-journal")):
            continue
        require(regular(p), "共享数据含非常规文件，暂停更新")
        shutil.copy2(p, dest / p.name)
    require(regular(home / "state.sqlite"), "索引文件不安全")
    with local_db(home) as source:
        with contextlib.closing(sqlite3.connect(dest / "state.sqlite")) as db:
            source.backup(db)
            require(db.execute("PRAGMA journal_mode=DELETE").fetchone() == ("delete",), "无法完成独立快照")
    db_check(dest)


class Updater:
    def __init__(self, app, support):
        self.app, self.support = app, support
        self.home = support / "state"
        secure_dir(support)
        secure_dir(self.home)
        self.cache = support / "updates"
        self.backups = support / "backups"
        for p in (self.cache, self.backups):
            p.mkdir(mode=0o700, exist_ok=True)
            secure_dir(p)
        self.state = self.cache / "status.json"
        self.pending = self.cache / "transaction.json"
        self.feed = self.cache / "update.json"
        self.signature = self.cache / "update.json.sig"
        ident = info(app)
        require(ident["CFBundleIdentifier"] == ID, "应用标识不符")
        self.version = ident["CFBundleShortVersionString"]
        number(self.version)
        self.key = ident["SUPublicEDKey"]
        self.verifier = app / "Contents/MacOS/UpdateVerifier"
        require(len(base64.b64decode(self.key, validate=True)) == 32, "更新公钥无效")
        self.reload()

    def reload(self):
        self.data = dict(DEFAULTS, phase="idle", latest="", notes="", lastCheck=0, message="")
        self.data.update(read(self.state, {}))
        self.data["version"] = self.version

    def save(self, phase, msg, **kwargs):
        self.data.update(phase=phase, message=msg, version=self.version, **kwargs)
        write(self.state, self.data)
        return self.data

    def manifest(self):
        require(regular(self.signature) and self.signature.stat().st_size < 256
                and regular(self.feed) and self.feed.stat().st_size <= 65536, "请重新检查更新")
        item = check_feed(self.verifier, self.key, self.feed, self.signature.read_text().strip())
        require(number(item["version"]) > number(self.version)
                and item["version"] == self.data["latest"], "目标版本已变化，请重新检查更新")
        return item

    def check(self):
        self.save("checking", "正在检查更新…", lastCheck=int(time.time()))
        with tempfile.TemporaryDirectory(dir=self.cache) as w:
            f, s = Path(w) / "update.json", Path(w) / "update.json.sig"
            fetch(BASE + "/latest/download/update.json", f, 65536)
            fetch(BASE + "/latest/download/update.json.sig", s, 256)
            item = check_feed(self.verifier, self.key, f, s.read_text().strip())
            version = item["version"]
            if number(version) <= number(self.version):
                return self.save("current", "已是最新正式版。", latest=self.version, notes="")
            os.replace(f, self.feed)
            os.replace(s, self.signature)
        if self.cached(item):
            return self.save("ready", "更新包已就绪。", latest=version, notes=item["notes"])
        return self.save("available", "有可用更新。", latest=version, notes=item["notes"])

    def cached(self, item):
        archive = self.cache / item["asset"]
        return regular(archive) and archive.stat().st_size == item["size"] and digest(archive) == item["sha256"]

    def download(self):
        item = self.manifest()
        self.save("downloading", "正在下载并验证更新包…")
        if not self.cached(item):
            with tempfile.TemporaryDirectory(dir=self.cache) as w:
                path = Path(w) / "download"
                fetch(BASE + "/download/v" + item["version"] + "/" + item["asset"], path, item["size"])
                require(regular(path) and path.stat().st_size == item["size"] and digest(path) == item["sha256"],
                        "更新包内容不完整或校验失败。")
                verify(self.verifier, self.key, item["signature"], path)
                os.replace(path, self.cache / item["asset"])
        verify(self.verifier, self.key, item["signature"], self.cache / item["asset"])
        return self.save("ready", "更新包已验证，可以安装。")

    def idle(self):
        return all(not f.exists() or time.time() - f.stat().st_mtime >= IDLE
                   for f in (self.home / "desktop-dsh.seen", self.home / "desktop-codex.seen"))

    def recover(self):
        point = read(self.pending)
        require(re.fullmatch(r"[0-9a-f]{32}", point["id"]), "回退记录无效")
        saved = self.backups / point["id"]
        secure_dir(saved)
        archive = saved / "app.zip"
        require(regular(archive) and digest(archive) == point["digest"], "备份验证失败，保留现场")
        with tempfile.TemporaryDirectory(dir=self.cache) as w:
            previous = Path(w) / "restore"
            unpack(archive, previous)
            validate_bundle(previous, point["from"], self.key)
            # Use the known-good client even if the new client cannot start.
            stop(previous, self.home)
            if info(self.app)["CFBundleShortVersionString"] != point["from"]:
                swap(previous, self.app)
            self.version = point["from"]
            if (saved / "state").exists() and self.home.stat().st_ino == point["inode"]:
                require(digest(saved / "state/state.sqlite") == point["database"], "备份数据校验失败")
                snapshot(saved / "state", Path(w) / "restored-state")
                swap(Path(w) / "restored-state", self.home)
            db_check(self.home)
            if point["running"]:
                start(self.app, self.home)
            write(self.home / "desktop.json", point["binding"])
            if point["running"]:
                require(desk(self.app, self.home, "status")["running"], "原服务恢复失败")
        self.save("rolled_back", "新版自检未通过，已恢复原版本和共享数据。", failed=point["to"])
        os.replace(self.pending, saved / "rolled-back.json")
        return self.data

    def install(self, automatic=False):
        item = self.manifest()
        require(self.cached(item), "缓存校验失败，请重新下载。")
        archive = self.cache / item["asset"]
        verify(self.verifier, self.key, item["signature"], archive)
        validate_bundle(self.app, self.version, self.key)
        with tempfile.TemporaryDirectory(dir=self.cache) as w:
            new = Path(w) / "incoming"
            unpack(archive, new)
            validate_bundle(new, item["version"], self.key)
            require(self.app.stat().st_dev == new.stat().st_dev, "应用与数据目录需要位于同一磁盘。")
            if automatic and not self.idle():
                return self.save("waiting", "近期有共享请求，空闲后再安装。")
            self.save("installing", "正在备份并检查新版…")
            archive_app(self.app, Path(w) / "app.zip")
            old_digest = digest(Path(w) / "app.zip")
            with lock(self.home / "desktop-change.lock"), lock(self.home / "launch.lock"):
                previous = desk(self.app, self.home, "status")
                require(previous["managed"] and previous["dsh"] and previous["codex"], "请检查桌面绑定。")
                if automatic and (not previous["enabled"] or not self.idle()):
                    return self.save("waiting", "近期有共享请求，空闲后再安装。")
                config = self.home / "desktop.json"
                binding = read(config)
                count = db_check(self.home)
                saved = self.backups / uuid.uuid4().hex
                saved.mkdir(mode=0o700)
                (Path(w) / "app.zip").rename(saved / "app.zip")
                point = dict(id=saved.name, digest=old_digest, binding=binding,
                             running=previous["running"], inode=self.home.stat().st_ino,
                             count=count, to=item["version"], **{"from": self.version})
                write(self.pending, point)
                try:
                    write(config, dict(binding, enabled=False))
                    stop(self.app, self.home)
                    point["count"] = count = db_check(self.home)
                    write(self.pending, point)
                    snapshot(self.home, saved / "staging")
                    point["database"] = digest(saved / "staging/state.sqlite")
                    write(self.pending, point)
                    (saved / "staging").rename(saved / "state")
                    swap(new, self.app)
                    self.version = item["version"]
                    if previous["enabled"]:
                        start(self.app, self.home)
                    health(self.app, self.support, previous, count)
                    continuity(saved / "state", self.home)
                    for f in ("config.json", "desktop-files.json", "deepseek-v4.json", "language.sqlite"):
                        if (saved / "state" / f).is_file():
                            require(digest(saved / "state" / f) == digest(self.home / f), "用户设置出现变化")
                    write(config, binding)
                    self.save("installed", "更新完成，已通过本机自检。", failed="")
                    os.replace(self.pending, saved / "installed.json")
                except Exception:
                    return self.recover()
        return self.data

    def dispatch(self, action, prefs=None):
        with lock(self.cache / "update.lock"):
            self.reload()
            require(info(self.app)["CFBundleShortVersionString"] == self.version, "版本已变更，请重开面板。")
            if self.pending.exists():
                with lock(self.home / "desktop-change.lock"), lock(self.home / "launch.lock"):
                    return self.recover()
            if self.data.get("phase") in ("checking", "downloading", "installing"):
                self.save("error", "上次操作已中断，请重新检查更新。", lastCheck=0)
            if action == "status":
                return self.data
            try:
                if action == "preferences":
                    require(isinstance(prefs, dict) and prefs.keys() == DEFAULTS.keys()
                            and all(type(x) is bool for x in prefs.values()), "无效的更新选项")
                    self.data.update(prefs)
                    write(self.state, self.data)
                    return self.data
                if action == "check":
                    return self.check()
                if action == "download":
                    return self.download()
                if action == "install":
                    return self.install()
                require(action == "tick", "不支持的更新操作")
                if not self.data["autoCheck"]:
                    return self.data
                if abs(time.time() - self.data["lastCheck"]) >= DAY:
                    self.check()
                if self.data.get("failed") == self.data.get("latest"):
                    return self.data
                if self.data["autoDownload"] and self.data["phase"] == "available":
                    self.download()
                if self.data["autoInstall"] and self.data["phase"] in ("ready", "waiting"):
                    return self.install(automatic=True)
                return self.data
            except NoRelease as exc:
                return self.save("idle", str(exc), latest="", notes="")
            except UpdateError as exc:
                return self.save("error", str(exc))
            except (OSError, ValueError, TypeError, KeyError, subprocess.SubprocessError,
                    zipfile.BadZipFile, sqlite3.Error, RuntimeError):
                return self.save("error", "更新未完成，请核对本机状态后重试。")


def main():
    os.umask(0o077)
    p = argparse.ArgumentParser()
    p.add_argument("--support", type=Path, required=True)
    p.add_argument("action", choices=("check", "status", "download", "install", "preferences", "tick"))
    args = p.parse_args()
    support = Path.home() / "Library/Application Support/MemoryBridge"
    app = Path(__file__).resolve().parents[4]
    require(args.support == support and app in (Path.home() / "Applications" / NAME, Path("/Applications") / NAME),
            "请从已安装的应用管理更新")
    prefs = json.loads(sys.stdin.buffer.read(4096)) if args.action == "preferences" else None
    updater = Updater(app, support)
    try:
        data = updater.dispatch(args.action, prefs)
    except BlockingIOError:
        updater.reload()
        data = updater.data
    print(json.dumps(data, ensure_ascii=False))


if __name__ == "__main__":
    try:
        main()
    except Exception:
        print(json.dumps({"error":"更新服务需要检查，请确认应用位置与备份。"},ensure_ascii=False))
        sys.exit(1)
