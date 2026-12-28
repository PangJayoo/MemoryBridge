"""Reversible local desktop bindings for one project or one shared library.

The user config is only opened for writing by the explicit install/remove actions.
Run status or preview without printing host settings or the contents of the index.
"""

import argparse
import fcntl
import hashlib
import json
import os
import shlex
import stat
import subprocess
import sys
import uuid
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
EXE = ROOT / "bin/memorybridge"
if not EXE.is_file():
    EXE = ROOT / "target/release/memorybridge"
EVENTS = ("UserPromptSubmit", "PostCompact")
ADAPTER = ROOT / "adapters/dsh.mjs"
ENTRY = "memorybridge-desktop"
BEGIN = "# MemoryBridge desktop / begin"
END = "# MemoryBridge desktop / end"


def raw(path):
    if path.is_symlink():
        raise ValueError(f"拒绝链接文件 {path.name}")
    if not path.exists():
        return None
    info = path.stat()
    if (
        not stat.S_ISREG(info.st_mode)
        or info.st_nlink != 1
        or info.st_size > 4 * 1024 * 1024
    ):
        raise ValueError(f"无法安全更新 {path.name}")
    return path.read_bytes()


def sha(data):
    return None if data is None else hashlib.sha256(data).hexdigest()


def encoded(obj):
    return (json.dumps(obj, ensure_ascii=False, indent=2) + "\n").encode()


def ensure_dir(path):
    if path.is_symlink() or not path.is_dir() or path.resolve() != path:
        raise ValueError(f"目录不存在或路径不匹配 {path.name}")


def write_checked(path, old, new):
    ensure_dir(path.parent)
    if raw(path) != old:
        raise RuntimeError(f"{path.name} 已被更新，请重新检查")
    if old == new:
        return
    temp = path.with_name("." + path.name + "." + uuid.uuid4().hex + ".tmp")
    with temp.open("xb") as file:
        file.write(new)
        file.flush()
        os.fsync(file.fileno())
    if raw(path) != old:
        raise RuntimeError(f"{path.name} 同时被修改，已停止")
    if old is not None:
        os.replace(temp, path)
    else:
        # link() fails if another process has created the destination.
        os.link(temp, path)
        temp.unlink()


def reject_duplicates(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError("hooks.json 存在重复字段")
        result[key] = value
    return result


def read_hooks(data):
    obj = {} if data is None else json.loads(data, object_pairs_hook=reject_duplicates)
    if not isinstance(obj, dict) or not isinstance(obj.get("hooks", {}), dict):
        raise ValueError("不支持的 Codex 钩子结构")
    return obj


def stamp(path):
    if not path.is_symlink() and path.is_file():
        return int(path.stat().st_mtime)
    return 0


class Desktop:
    def __init__(self, home):
        self.home = home.resolve()
        ensure_dir(self.home)
        if self.home.stat().st_mode & 0o077:
            raise ValueError("公共库需要 0700 目录")
        self.config = json.loads(raw(self.home / "config.json"))
        projects = self.config["projects"]
        if len(projects) != 1:
            raise ValueError("桌面接入需要一份项目或共享库配置")
        self.library = projects[0].get("library") is not None
        targets = set(projects[0]["targets"])
        if not {"dsh", "codex"} <= targets or (not self.library and len(targets) != 2):
            raise ValueError("桌面接入需要同时启用 DSH 和 Codex")
        self.project = projects[0]
        self.root = Path(self.project["root"])
        personal = Path.home().resolve()
        self.codex = personal / ".codex/hooks.json"
        self.profile = personal / ".dsh/profiles/desktop"
        self.dsh = self.profile / "cordis.patch.yml"
        self.loader = self.profile / "memorybridge.desktop.mjs"
        self.mode = self.home / "desktop.json"
        self.record = self.home / "desktop-files.json"
        self.mb = [str(EXE), "--home", str(self.home)]
        self.adapter = ADAPTER
        hook_exe, hook_home = EXE, self.home
        if self.home == personal / "Library/Application Support/MemoryBridge/state":
            settings = json.loads(raw(self.home.parent / "Bridge.json") or b"{}")
            if settings.get("legacyRoot"):
                legacy = Path(settings["legacyRoot"])
                hook_home = Path(settings["legacyHome"])
                hook_exe = legacy / "bin/memorybridge"
                self.adapter = legacy / "adapters/dsh.mjs"
                if (
                    not legacy.is_absolute() or legacy.resolve() != legacy
                    or hook_home.resolve(strict=True) != self.home
                    or hook_exe.resolve(strict=True) != EXE.resolve(strict=True)
                    or self.adapter.resolve(strict=True) != ADAPTER.resolve(strict=True)
                ):
                    raise ValueError("请检查原有的桌面接入路径")
        self.command = shlex.join([str(hook_exe), "--home", str(hook_home), "desktop-hook", "codex"])
        self.rule = {
            "hooks": [{"type": "command", "command": self.command, "timeout": 3}]
        }
        self.options = {
            "root": str(self.root),
            "home": str(hook_home),
            "executable": str(hook_exe),
            "desktop": True,
        }

    def state(self, enabled):
        return {
            "version": 2 if self.library else 1,
            "root": str(self.root),
            "project": self.project["id"],
            "enabled": enabled,
        }

    def enabled(self):
        return json.loads(raw(self.mode) or b"{}") == self.state(True)

    def toggle(self, enabled):
        old = raw(self.mode)
        if old is not None and json.loads(old) not in [
            self.state(True),
            self.state(False),
        ]:
            raise RuntimeError("桌面绑定已变更，请核对项目")
        write_checked(self.mode, old, encoded(self.state(enabled)))

    def module(self):
        return (
            """// MemoryBridge desktop adapter. Managed locally.
import { appendFileSync, utimesSync, lstatSync } from "node:fs";
import { join } from "node:path";
export const name = "memorybridge-desktop";
const options = """
            + json.dumps(self.options, ensure_ascii=False)
            + """;
export async function apply(ctx) {
  try {
    const adapter = await import("""
            + json.dumps(self.adapter.as_uri())
            + """);
    adapter.attach(ctx, options);
    const target = join(options.home, "desktop-dsh.loaded");
    try { appendFileSync(target, "", {flag:"ax", mode:0o600}); } catch {}
    const stat = lstatSync(target);
    if (stat.isFile() && stat.nlink === 1) utimesSync(target, new Date(), new Date());
  } catch {
    ctx.logger?.warn?.("MemoryBridge is unavailable. Native memory remains enabled.");
  }
}
"""
        ).encode()

    def block(self):
        return (
            BEGIN
            + "\n- insert:\n    - id: "
            + ENTRY
            + "\n      name: "
            + json.dumps(str(self.loader), ensure_ascii=False)
            + "\n"
            + END
            + "\n"
        ).encode()

    def hooks(self, data, insert):
        obj = read_hooks(data)
        hooks = obj.setdefault("hooks", {})
        counts = {}
        for evt in EVENTS:
            rows = hooks.get(evt, [])
            if not isinstance(rows, list):
                raise ValueError("无法合并 " + evt)
            found = 0
            for row in rows:
                if not isinstance(row, dict) or not isinstance(row.get("hooks"), list):
                    raise ValueError("无法解析 " + evt)
                if row == self.rule:
                    found += 1
                elif any(
                    "memorybridge" in str(x.get("command", "")).lower()
                    for x in row["hooks"]
                    if isinstance(x, dict)
                ):
                    raise ValueError("已有其他 MemoryBridge 接入，请先确认来源")
            counts[evt] = found
            if found > 1:
                raise ValueError("发现重复的 " + evt)
            if insert and not found:
                hooks[evt] = rows + [self.rule]
            if not insert and found:
                left = [row for row in rows if row != self.rule]
                if left:
                    hooks[evt] = left
                else:
                    hooks.pop(evt, None)
        return obj, counts

    def add_dsh(self, data):
        if data is None:
            raise ValueError("请先在桌面应用创建 DSH 配置")
        original = data.decode()
        if original.count(self.block().decode()) == 1:
            return data
        if (
            ENTRY in original
            or self.loader.name in original
            or BEGIN in original
            or END in original
        ):
            raise ValueError("已有不同的桌面适配器，未覆盖")
        active = [
            line
            for line in original.splitlines()
            if line.strip() and not line.lstrip().startswith("#")
        ]
        if active == ["[]"]:
            original = (
                "\n".join(line for line in original.splitlines() if line != "[]") + "\n"
            )
        elif active and not active[0].startswith("- "):
            raise ValueError("桌面配置不是补丁列表，未更新")
        return (
            original + ("" if original.endswith("\n") else "\n")
        ).encode() + self.block()

    def status(self):
        try:
            _, counts = self.hooks(raw(self.codex), True)
            cx = all(counts[x] == 1 for x in EVENTS)
        except (ValueError, OSError):
            cx = False
        text = (raw(self.dsh) or b"").decode()
        ds = (
            raw(self.loader) == self.module()
            and text.count(ENTRY) == 1
            and str(self.loader) in text
        )
        running = self.call("ping", timeout=1, strict=False).get("reason") == "ready"
        details = self.call("status", timeout=4, strict=False) if running else {}
        info = (details.get("projects") or [{}])[0]
        srcs = info.get("sources", [])
        limits = self.config.get("limits", {})
        since = stamp(self.record)

        def current(name):
            when = stamp(self.home / ("desktop-" + name))
            return when if since and when >= since else 0

        last = {a: current(a + ".seen") for a in ("codex", "dsh")}
        hits = {
            a: sum(
                c["requests"]
                for c in info.get("counters", [])
                if c["agent"] == a and c["reason"] == "selected"
            )
            for a in last
        }
        return dict(
            managed=bool(since),
            library=self.library,
            lexicon=info.get("lexicon", {}),
            enabled=self.enabled(),
            running=running,
            synced=bool(details.get("synced")),
            project=self.project["id"],
            root=str(self.root),
            codex=cx,
            dsh=ds,
            loaded=current("dsh.loaded"),
            last=last,
            hits=hits,
            facts=info.get("live_facts", 0),
            sources=len(srcs) if running else len(self.project["sources"]),
            healthy=sum(bool((i.get("scan") or {}).get("healthy")) for i in srcs),
            budget=limits.get("auto", 256),
            session=limits.get("session", 1024),
            conflicts=info.get("conflicting_topics", 0),
            pending=info.get("suspect", 0),
        )

    def call(self, op, *, data=None, timeout=3, strict=True):
        try:
            p = subprocess.run(
                [*self.mb, op],
                input=json.dumps(data).encode() if data else b"",
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                timeout=timeout,
                cwd=self.home,
            )
            if p.returncode:
                raise RuntimeError("服务未就绪，请稍后再试")
            return json.loads(p.stdout)
        except (ValueError, OSError, RuntimeError, subprocess.SubprocessError):
            if strict:
                raise
            return {}

    def start(self):
        ensure_dir(self.root)
        if not self.enabled():
            raise RuntimeError("共享已暂停")
        from pair import start

        start(self.mb, self.home)
        if not self.enabled():
            self.stop_worker()
            raise RuntimeError("共享已暂停")

    def stop_worker(self):
        # The on-demand launcher holds this lock until the socket is ready.
        # Close admission first, then stop any already-starting process.
        gate = self.home / "launch.lock"
        if gate.is_symlink():
            raise ValueError("启动锁不可用")
        with gate.open("ab") as handle:
            fcntl.flock(handle, fcntl.LOCK_EX)
            self.call("stop", strict=False)

    def snapshot(self):
        """Only index metadata. Do not inspect either desktop profile."""
        details = self.call("status", timeout=5)
        info = details["projects"][0]
        sources = info["sources"]
        limits = details["limits"]
        return dict(
            offline=True,
            managed=False,
            enabled=False,
            running=False,
            synced=details["synced"],
            library=self.library,
            lexicon=info["lexicon"],
            root=str(self.root),
            codex=False,
            dsh=False,
            loaded=0,
            last={},
            facts=info["live_facts"],
            sources=len(sources),
            healthy=sum(bool((s.get("scan") or {}).get("healthy")) for s in sources),
            budget=limits["auto"],
            session=limits["session"],
            conflicts=info["conflicting_topics"],
            pending=info["suspect"],
        )

    def preview(self, agent, question, cwd=None, offline=False):
        if not offline and not self.enabled():
            raise RuntimeError("共享已暂停")
        if (
            agent not in ("codex", "dsh")
            or not question.strip()
            or len(question) > 1000
        ):
            raise ValueError("请输入 1 到 1000 个字符")
        directory = self.root if cwd is None else cwd.resolve(strict=True)
        if not directory.is_dir() or not directory.is_relative_to(self.root):
            raise ValueError("预览目录超出接入范围")
        if not self.library and directory != self.root:
            raise ValueError("单项目预览请使用项目根目录")
        if not offline:
            self.start()
        return self.call(
            "preview" if offline else "recall",
            data=dict(
                action="preview",
                dsh_gpt=not offline
                and agent == "dsh"
                and raw(self.home / "desktop-dsh.gpt") == b"1",
                cwd=str(directory),
                agent=agent,
                session="preview-" + str(uuid.uuid4()),
                turn="1",
                text=question,
            ),
        )

    def plan(self):
        ensure_dir(self.root)
        ensure_dir(self.codex.parent)
        ensure_dir(self.profile)
        if not ADAPTER.is_file() or not EXE.is_file():
            raise ValueError("接入程序缺失")
        cx = raw(self.codex)
        ds = raw(self.dsh)
        js = raw(self.loader)
        if js is not None and js != self.module():
            raise ValueError("同名 DSH 模块已存在，未覆盖")
        cfg, found = self.hooks(cx, True)
        added = self.add_dsh(ds)
        return [
            (self.loader, js, self.module()),
            (self.dsh, ds, added),
            (self.codex, cx, cx if all(found.values()) else encoded(cfg)),
        ]

    def archive(self, path, data):
        if not data == raw(path):
            raise RuntimeError("配置已变更，未移动")
        folder = self.home / "desktop-recovery"
        folder.mkdir(exist_ok=True, mode=0o700)
        ensure_dir(folder)
        os.rename(path, folder / (path.name + "." + uuid.uuid4().hex))

    def commit(self, ops):
        saved = []
        try:
            for path, before, after in ops:
                if before == after:
                    continue
                if after is None:
                    self.archive(path, before)
                else:
                    write_checked(path, before, after)
                saved.append((path, before, after))
        except Exception as err:
            incomplete = []
            for path, before, after in reversed(saved):
                try:
                    if before is None:
                        self.archive(path, after)
                    else:
                        write_checked(path, after, before)
                except Exception:
                    incomplete.append(path.name)
            if incomplete:
                raise RuntimeError(
                    "已保留现场，需检查 " + "、".join(incomplete)
                ) from err
            raise

    def install(self, expected=None):
        ops = self.plan()
        if expected and [sha(b) for _, b, _ in ops] != expected:
            raise RuntimeError("待安装内容与预检不一致")
        rec = raw(self.record)
        old_mode = raw(self.mode)
        if old_mode is not None and json.loads(old_mode) not in [
            self.state(True),
            self.state(False),
        ]:
            raise ValueError("已有其他项目的桌面绑定")
        if rec is not None:
            if json.loads(rec).get("version") != 1:
                raise ValueError("不支持当前安装记录")
            if any(old != new for _, old, new in ops):
                raise RuntimeError("已存在绑定记录，配置与安装时不同，请先核对")
            self.toggle(True)
            return
        if any(old == new for _, old, new in ops):
            raise ValueError("存在手动安装或不完整接入，已保留")
        manifest = {"version": 1, "files": {}}
        for path, old, new in ops:
            item = {"before": sha(old), "after": sha(new)}
            if old is not None:
                item["length"] = len(old)
                # An appended YAML block is undone by its boundary. Only keep
                # a copy when a pre-existing JSON or empty YAML list was rebuilt.
                if not new.startswith(old):
                    item["prior"] = old.decode()
            manifest["files"][path.name] = item
        self.commit(
            [
                (self.record, None, encoded(manifest)),
                *ops,
                (self.mode, old_mode, encoded(self.state(True))),
            ]
        )

    def remove(self):
        rec = raw(self.record)
        if rec is None:
            raise ValueError("没有由此安装器记录的接入")
        data = json.loads(rec)["files"]
        changes = []
        for path in [self.codex, self.dsh, self.loader]:
            before = raw(path)
            meta = data[path.name]
            if sha(before) == meta["before"]:
                continue
            if sha(before) == meta["after"]:
                target = meta["before"]
                old = (
                    None
                    if target is None
                    else (
                        meta["prior"].encode()
                        if "prior" in meta
                        else before[: meta["length"]]
                    )
                )
                if sha(old) != target:
                    raise RuntimeError("原始配置校验失败")
            elif before is None:
                raise ValueError("部分配置缺失，请先核对")
            elif path == self.codex:
                changed, counts = self.hooks(before, False)
                if not all(counts.values()):
                    raise RuntimeError("Codex 条目已变更，请先核对")
                old = encoded(changed)
                if changed == {"hooks": {}} and meta["before"] is None:
                    old = None
            elif path == self.dsh and before.count(self.block()) == 1:
                old = before.replace(self.block(), b"", 1)
                if not [
                    line
                    for line in old.splitlines()
                    if line.strip() and not line.lstrip().startswith(b"#")
                ]:
                    old += b"[]\n"
            else:
                raise RuntimeError(f"{path.name} 中的接入条目已变化，请先核对")
            changes.append((path, before, old))
        self.toggle(False)
        self.stop_worker()
        self.commit([*changes, (self.record, rec, None)])

    def diagnostic(self):
        return dict(
            project=self.project["id"],
            root=str(self.root),
            hooks=self.command,
            events=list(EVENTS),
            files=[
                dict(file=str(p), before=sha(old), after=sha(new), size=len(new))
                for p, old, new in self.plan()
            ],
        )


def main():
    os.umask(0o077)
    parser = argparse.ArgumentParser()
    parser.add_argument("--home", type=Path, required=True)
    parser.add_argument(
        "action",
        choices=["plan", "install", "status", "pause", "resume", "preview", "remove"],
    )
    parser.add_argument("--agent", choices=["dsh", "codex"])
    parser.add_argument("--cwd", type=Path)
    parser.add_argument("--offline", action="store_true")
    parser.add_argument("--expect", nargs=3)
    args = parser.parse_args()
    sys.path.insert(0, str(Path(__file__).resolve().parent))
    desktop = Desktop(args.home)
    if args.offline:
        if args.action == "status":
            return desktop.snapshot()
        if args.action == "preview":
            return desktop.preview(args.agent, sys.stdin.read(4096), args.cwd, True)
        raise ValueError("离线预览只支持检索和查看索引状态")
    if args.action == "plan":
        return desktop.diagnostic()
    if args.action == "status":
        return desktop.status()
    if args.action == "preview":
        return desktop.preview(args.agent, sys.stdin.read(4096), args.cwd)
    lock = desktop.home / "desktop-change.lock"
    if lock.is_symlink():
        raise ValueError("设置锁不可用")
    with lock.open("ab") as handle:
        fcntl.flock(handle, fcntl.LOCK_EX | fcntl.LOCK_NB)
        if args.action == "install":
            expected = (
                [None if h == "new" else h for h in args.expect]
                if args.expect
                else None
            )
            desktop.install(expected)
        elif args.action == "remove":
            desktop.remove()
        elif args.action == "pause":
            desktop.toggle(False)
            desktop.stop_worker()
        elif args.action == "resume":
            ensure_dir(desktop.root)
            state = desktop.status()
            if not (state["managed"] and state["codex"] and state["dsh"]):
                raise ValueError("桌面接入尚未就绪，请检查设置")
            desktop.toggle(True)
            try:
                desktop.start()
            except Exception:
                desktop.toggle(False)
                raise
        return desktop.status()


if __name__ == "__main__":
    try:
        print(json.dumps(main(), ensure_ascii=False))
    except (
        ValueError,
        RuntimeError,
        OSError,
        subprocess.SubprocessError,
        KeyError,
        TypeError,
    ) as err:
        print(json.dumps({"error": str(err)}, ensure_ascii=False))
        sys.exit(1)
