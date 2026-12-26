"""Hermes plugin for local, direct conversations. Does not register a memory provider."""

import json
import os
import subprocess
from pathlib import Path
from threading import Lock

_pending = {}
_lock = Lock()


def recall(
    *,
    platform="",
    parent_session_id="",
    session_id="",
    turn_id="",
    user_message="",
    **_,
):
    if (
        platform not in {"cli", "tui"}
        or parent_session_id
        or not session_id
        or not turn_id
        or not isinstance(user_message, str)
        or not user_message.strip()
    ):
        return None
    try:
        cwd = str(Path.cwd())
    except OSError:
        return None
    with _lock:
        if len(_pending) >= 256:
            _pending.pop(next(iter(_pending)))
        _pending[(session_id, turn_id)] = cwd
    return _invoke(
        {
            "cwd": cwd,
            "platform": platform,
            "session_id": str(session_id),
            "turn_id": str(turn_id),
            "user_message": user_message,
        }
    )


def handoff(*, session_id="", turn_id="", platform="", assistant_response="", **_):
    # Only turns admitted by pre_llm_call have a known private parent.
    with _lock:
        cwd = _pending.pop((session_id, turn_id), None)
    if (
        cwd is None
        or platform not in {"cli", "tui"}
        or not isinstance(assistant_response, str)
    ):
        return
    lines = [s.strip().lstrip("-*+ ") for s in assistant_response.splitlines()]
    selected = [
        s
        for s in lines
        if len(s) <= 130
        and s.startswith(
            ("已完成", "待验证", "待完成", "下一步", "Completed:", "Next:")
        )
    ][:2]
    if selected:
        _invoke(
            {
                "cwd": cwd,
                "platform": platform,
                "event": "handoff",
                "session_id": str(session_id),
                "turn_id": str(turn_id),
                "text": "\n".join(selected),
            }
        )


def _invoke(payload):
    home = Path(os.getenv("MEMORYBRIDGE_HOME") or Path.home() / ".memorybridge")
    binary = Path(
        os.getenv("MEMORYBRIDGE_BIN")
        or home / "bin" / ("memorybridge.exe" if os.name == "nt" else "memorybridge")
    )
    if not binary.is_absolute() or not home.is_absolute():
        return None
    try:
        proc = subprocess.run(
            [str(binary), "--home", str(home), "hook", "hermes"],
            input=json.dumps(payload).encode(),
            capture_output=True,
            timeout=0.2,
            check=True,
        )
        result = json.loads(proc.stdout)
        if (
            isinstance(result, dict)
            and isinstance(result.get("context"), str)
            and result["context"]
        ):
            return {"context": result["context"]}
    except (OSError, ValueError, subprocess.SubprocessError):
        pass
    return None


def register(ctx):
    ctx.register_hook("pre_llm_call", recall)
    ctx.register_hook("post_llm_call", handoff)
