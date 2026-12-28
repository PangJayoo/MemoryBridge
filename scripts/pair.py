"""Launch two native clients for one project with session-scoped hooks, no profile edits."""

import argparse
import json
import os
import shlex
from pathlib import Path
import subprocess
import sys
import time
import uuid

ROOT = Path(__file__).resolve().parents[1]
BINARY = ROOT / "bin/memorybridge"
if not BINARY.exists():
    BINARY = ROOT / "target/release/memorybridge"


def hook_flags(exe, home):
    # User hooks are also loaded by the CLI. Reusing their registration avoids
    # sending the same turn through a second, session-scoped command.
    persistent = (
        Path(os.environ.get("CODEX_HOME", Path.home() / ".codex")) / "hooks.json"
    )
    resident = {}
    if persistent.is_file() and not persistent.is_symlink():
        resident = json.loads(persistent.read_text()).get("hooks", {})
    expected = shlex.join([str(exe), "--home", str(home), "desktop-hook", "codex"])
    if home == Path.home() / "Library/Application Support/MemoryBridge/state":
        meta = home.parent / "Bridge.json"
        if meta.is_file() and not meta.is_symlink():
            settings = json.loads(meta.read_text())
            if settings.get("legacyRoot"):
                old = Path(settings["legacyRoot"]) / "bin/memorybridge"
                prior = Path(settings["legacyHome"])
                if old.resolve() == exe and prior.resolve() == home:
                    expected = shlex.join([str(old), "--home", str(prior), "desktop-hook", "codex"])
    native = json.loads(
        subprocess.check_output(
            [str(exe), "--home", str(home), "codex-hooks"], text=True
        )
    )
    flags = []
    for event, entries in native["hooks"].items():
        if any(
            command.get("command") == expected
            for row in resident.get(event, [])
            for command in row.get("hooks", [])
        ):
            continue
        if (
            event not in ("UserPromptSubmit", "PostCompact", "Stop")
            or len(entries) != 1
        ):
            raise ValueError("unexpected hook event")
        cmd = entries[0]["hooks"][0]
        command = json.dumps(cmd["command"], ensure_ascii=False)
        value = '[{hooks=[{type="command",command=' + command + ",timeout=2}]}]"
        flags += ["-c", f"hooks.{event}={value}"]
    return flags


def overlay(home, adapter):
    path = home / "dsh-overlay.yml"
    text = (
        "- insert:\n    - id: memorybridge\n      name: "
        + json.dumps(str(adapter), ensure_ascii=False)
        + "\n"
    )
    if path.is_symlink():
        raise ValueError("invalid adapter path")
    try:
        with path.open("x") as f:
            f.write(text)
    except FileExistsError:
        if path.read_text() != text:
            raise ValueError(f"existing overlay differs from this installation: {path}")
    return path


def awake(mb):
    return subprocess.run([*mb, "ping"], capture_output=True, timeout=2).returncode == 0


def start(mb, home):
    if awake(mb):
        return
    gate = home / "launch.lock"
    if gate.is_symlink():
        raise ValueError("invalid launch lock")
    with gate.open("ab") as lock:
        if os.name == "posix":
            import fcntl

            fcntl.flock(lock.fileno(), fcntl.LOCK_EX)
        if not awake(mb):
            spawn_service(mb, home)


def spawn_service(mb, home):
    env = {
        k: v
        for k, v in os.environ.items()
        if k in {"HOME", "USER", "TMPDIR", "PATH", "LANG", "MEMORYBRIDGE_WATCH"}
    }
    log = home / "service.log"
    if log.is_symlink():
        raise ValueError("invalid service log path")
    with log.open("ab") as output:
        service = subprocess.Popen(
            [*mb, "serve"],
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=output,
            start_new_session=True,
            env=env,
            cwd=home,
        )
    until = time.monotonic() + 20
    while time.monotonic() < until:
        if awake(mb):
            return
        if service.poll() is not None:
            raise RuntimeError(f"service startup failed; see {log}")
        time.sleep(0.05)
    raise TimeoutError(f"service not ready; see {log}")


def main():
    os.umask(0o077)
    p = argparse.ArgumentParser(
        description="One project, optional DSH/Codex launch overlays. Does not modify host profiles."
    )
    p.add_argument("--home", type=Path, required=True)
    p.add_argument("--cwd", type=Path, help="Use a specific workspace in this library.")
    p.add_argument(
        "action",
        choices=[
            "start",
            "stop",
            "status",
            "doctor",
            "ping",
            "dsh",
            "codex",
            "probe",
            "plan",
        ],
    )
    p.add_argument("args", nargs=argparse.REMAINDER)
    opt = p.parse_args()
    if (
        (opt.home.is_symlink() and opt.home.resolve() != Path.home() / "Library/Application Support/MemoryBridge/state")
        or not opt.home.is_dir()
        or opt.home.stat().st_mode & 0o077
    ):
        raise SystemExit("choose an initialized private state directory (0700)")
    home = opt.home.resolve()
    conf = home / "config.json"
    if conf.is_symlink() or not conf.is_file():
        raise SystemExit("invalid config")
    config = json.loads(conf.read_text())
    if len(config["projects"]) != 1:
        raise SystemExit("pair requires a single project configuration")
    project = config["projects"][0]
    cwd = Path(project["root"])
    if opt.cwd is not None and opt.action in ("codex", "dsh", "plan", "probe"):
        selected = opt.cwd.resolve(strict=True)
        if not selected.is_dir() or not selected.is_relative_to(cwd) or (
            selected != cwd and project.get("library") is None
        ):
            raise SystemExit("choose a directory inside the configured workspace")
        cwd = selected
    exe = BINARY.resolve()
    mb = [str(exe), "--home", str(home)]
    if opt.action in ("stop", "status", "doctor", "ping"):
        if opt.action == "status":
            print("Service:", "running" if awake(mb) else "stopped", file=sys.stderr)
        return subprocess.call([*mb, opt.action])
    if opt.action == "plan":
        print(
            json.dumps(
                {
                    "project": project["id"],
                    "cwd": str(cwd),
                    "home": str(home),
                    "binary": str(exe),
                    "dsh": str(ROOT / "adapters/dsh.mjs"),
                    "codex": hook_flags(exe, home),
                },
                indent=2,
                ensure_ascii=False,
            )
        )
        return 0
    if opt.action in ("codex", "dsh") and opt.action not in project["targets"]:
        raise SystemExit("agent is not an authorized reader")
    start(mb, home)
    if opt.action == "start":
        return subprocess.call([*mb, "ping"])
    if opt.action == "probe":
        if len(opt.args) < 2 or opt.args[0] not in ("codex", "dsh"):
            raise SystemExit("probe AGENT QUESTION")
        meter = home / "desktop-dsh.gpt"
        data = dict(
            agent=opt.args[0],
            dsh_gpt=opt.args[0] == "dsh"
            and not meter.is_symlink()
            and meter.is_file()
            and meter.stat().st_size == 1
            and meter.read_bytes() == b"1",
            action="preview",
            cwd=str(cwd),
            session="probe-" + str(uuid.uuid4()),
            turn="1",
            text=" ".join(opt.args[1:]),
        )
        return subprocess.run(
            [*mb, "recall"], text=True, input=json.dumps(data)
        ).returncode
    os.chdir(cwd)
    if opt.action == "codex":
        os.execvp("codex", ["codex", *hook_flags(exe, home), *opt.args])
    os.environ.update(
        MEMORYBRIDGE_HOME=str(home),
        MEMORYBRIDGE_BIN=str(exe),
        MEMORYBRIDGE_HANDOFF="1" if project.get("handoff") else "0",
    )
    os.environ.pop("MEMORYBRIDGE_CORE_FILE", None)
    os.environ.pop("MEMORYBRIDGE_CORE_ROOT", None)
    cores = [
        s
        for s in project["sources"]
        if s["agent"] == "dsh" and s.get("live_core") is True
    ]
    if len(cores) == 1:
        os.environ.update(
            MEMORYBRIDGE_CORE_FILE=cores[0]["path"], MEMORYBRIDGE_CORE_ROOT=str(cwd)
        )
    args = opt.args
    if args and args[0] == "desktop":
        raise SystemExit("DSH desktop is managed by Electron. Choose tui or headless.")
    kind = args.pop(0) if args and args[0] in ("tui", "headless") else "tui"
    path = overlay(home, ROOT / "adapters/dsh.mjs")
    os.execvp("dsh", ["dsh", kind, "--patch", str(path), *args])


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (OSError, ValueError, RuntimeError, subprocess.SubprocessError) as e:
        sys.exit(str(e))
