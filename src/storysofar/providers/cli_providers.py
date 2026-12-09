from __future__ import annotations

import asyncio
import json
import os
import re
import shutil
import subprocess
import sys
from pathlib import Path
from typing import Any

from storysofar.config import settings
from storysofar.providers.base import LLMProvider, ProviderError


def _get_extended_search_path() -> str:
    """Build a PATH string including Windows User registry PATH and common CLI install dirs."""
    parts: list[str] = [os.environ.get("PATH", "")]

    if sys.platform == "win32":
        try:
            import winreg

            with winreg.OpenKey(winreg.HKEY_CURRENT_USER, r"Environment") as key:
                user_path, _ = winreg.QueryValueEx(key, "Path")
                if user_path:
                    parts.append(os.path.expandvars(user_path))
        except OSError:
            pass

        home = Path.home()
        local_app = Path(os.environ.get("LOCALAPPDATA", str(home / "AppData" / "Local")))
        roaming_app = Path(os.environ.get("APPDATA", str(home / "AppData" / "Roaming")))
        for candidate in (
            local_app / "agy" / "bin",
            home / ".local" / "bin",
            roaming_app / "npm",
            local_app / "Programs" / "Ollama",
        ):
            if candidate.is_dir():
                parts.append(str(candidate))
    else:
        home = Path.home()
        for candidate in (home / ".local" / "bin", Path("/usr/local/bin")):
            if candidate.is_dir():
                parts.append(str(candidate))

    return os.pathsep.join(p for p in parts if p)


def resolve_cli_path(cli_path: str) -> str | None:
    """Resolve an executable on PATH or common user install locations."""
    if os.path.sep in cli_path or (os.path.altsep and os.path.altsep in cli_path):
        p = Path(cli_path)
        return str(p) if p.is_file() else None
    found = shutil.which(cli_path)
    if found:
        return found
    return shutil.which(cli_path, path=_get_extended_search_path())


def is_cli_available(cli_path: str) -> bool:
    return resolve_cli_path(cli_path) is not None


def _run_cli_sync(cmd: list[str], stdin_text: str, timeout_seconds: float) -> str:
    resolved = resolve_cli_path(cmd[0])
    if not resolved:
        raise ProviderError(
            f"CLI executable '{cmd[0]}' was not found on PATH. Install it or configure its path."
        )
    full_cmd = [resolved, *cmd[1:]]
    try:
        completed = subprocess.run(
            full_cmd,
            input=stdin_text.encode("utf-8"),
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            timeout=timeout_seconds,
            check=False,
        )
    except subprocess.TimeoutExpired as exc:
        raise ProviderError(f"CLI '{cmd[0]}' timed out after {timeout_seconds}s.") from exc
    except OSError as exc:
        raise ProviderError(f"Failed to launch CLI '{cmd[0]}': {exc}") from exc

    stdout = (completed.stdout or b"").decode("utf-8", errors="replace").strip()
    stderr = (completed.stderr or b"").decode("utf-8", errors="replace").strip()

    if completed.returncode != 0:
        raise ProviderError(
            f"CLI '{cmd[0]}' exited with code {completed.returncode}: {stderr or stdout[:500]}"
        )
    if not stdout:
        raise ProviderError(f"CLI '{cmd[0]}' returned empty output. stderr: {stderr[:300]}")
    return stdout


async def _run_cli_with_stdin(
    cmd: list[str], stdin_text: str, timeout_seconds: float = 300.0
) -> str:
    return await asyncio.to_thread(_run_cli_sync, cmd, stdin_text, timeout_seconds)


def _list_agy_models_sync(cli_path: str) -> list[dict[str, str]]:
    resolved = resolve_cli_path(cli_path)
    if not resolved:
        return []
    try:
        completed = subprocess.run(
            [resolved, "models"],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            timeout=15.0,
            check=False,
        )
        stdout = (completed.stdout or b"").decode("utf-8", errors="replace")
    except Exception:
        return []

    models: list[dict[str, str]] = [{"id": "", "label": "Default (CLI setting)"}]
    seen: set[str] = {""}
    for line in stdout.splitlines():
        line = line.strip()
        if not line or line.lower().startswith("fetching"):
            continue
        if "\t" in line:
            mid, label = line.split("\t", 1)
            mid, label = mid.strip(), label.strip()
        else:
            parts = line.split(None, 1)
            mid = parts[0].strip()
            label = parts[1].strip() if len(parts) > 1 else mid
        if mid and mid not in seen:
            seen.add(mid)
            models.append({"id": mid, "label": label or mid})
    return models


async def list_agy_models(cli_path: str | None = None) -> list[dict[str, str]]:
    return await asyncio.to_thread(_list_agy_models_sync, cli_path or settings.agy_cli_path)


def _list_claude_models_sync(cli_path: str) -> list[dict[str, str]]:
    resolved = resolve_cli_path(cli_path)
    if not resolved:
        return []

    # Start with CLI default + standard aliases
    models: list[dict[str, str]] = [
        {"id": "", "label": "Default (CLI setting)"},
        {"id": "sonnet", "label": "Sonnet (latest)"},
        {"id": "opus", "label": "Opus (latest)"},
        {"id": "haiku", "label": "Haiku (latest)"},
    ]
    seen = {m["id"] for m in models}

    # Check claude --help for any additional advertised aliases (e.g. 'fable')
    try:
        completed = subprocess.run(
            [resolved, "--help"],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            timeout=8.0,
            check=False,
        )
        help_txt = (completed.stdout or b"").decode("utf-8", errors="replace")
        m = re.search(r"--model\s+<model>[\s\S]{0,220}?\(e\.g\.\s*([^)]+)\)", help_txt)
        if m:
            for alias in re.findall(r"'([a-z0-9._-]+)'", m.group(1), re.IGNORECASE):
                low = alias.lower()
                if low not in seen:
                    seen.add(low)
                    models.append({"id": low, "label": f"{alias.capitalize()} (latest)"})
    except Exception:
        pass

    # Also include any configured model from ~/.claude/settings.json
    try:
        claude_cfg = Path.home() / ".claude" / "settings.json"
        if claude_cfg.is_file():
            data = json.loads(claude_cfg.read_text(encoding="utf-8"))
            cfg_model = data.get("model")
            if isinstance(cfg_model, str) and cfg_model.strip() and cfg_model.strip() not in seen:
                seen.add(cfg_model.strip())
                models.insert(1, {"id": cfg_model.strip(), "label": f"{cfg_model.strip()} (configured)"})
    except Exception:
        pass

    return models


async def list_claude_models(cli_path: str | None = None) -> list[dict[str, str]]:
    return await asyncio.to_thread(_list_claude_models_sync, cli_path or settings.claude_cli_path)


class ClaudeCLIProvider(LLMProvider):
    name = "claude_cli"

    def __init__(
        self,
        model: str | None = None,
        cli_path: str | None = None,
        chunk_char_limit: int = 80000,
    ) -> None:
        self.model = model or settings.default_claude_model
        self.cli_path = cli_path or settings.claude_cli_path
        self.chunk_char_limit = chunk_char_limit

    async def _complete_raw(
        self,
        system_prompt: str,
        user_prompt: str,
        json_schema: dict[str, Any],
    ) -> str:
        cmd = [
            self.cli_path,
            "-p",
            "--output-format",
            "json",
            "--json-schema",
            json.dumps(json_schema),
            "--system-prompt",
            system_prompt,
        ]
        if self.model:
            cmd.extend(["--model", self.model])
        return await _run_cli_with_stdin(cmd, user_prompt)


class AgyCLIProvider(LLMProvider):
    name = "agy_cli"

    def __init__(
        self,
        model: str | None = None,
        cli_path: str | None = None,
        chunk_char_limit: int = 80000,
    ) -> None:
        self.model = model or settings.default_agy_model
        self.cli_path = cli_path or settings.agy_cli_path
        self.chunk_char_limit = chunk_char_limit

    async def _complete_raw(
        self,
        system_prompt: str,
        user_prompt: str,
        json_schema: dict[str, Any],
    ) -> str:
        cmd = [
            self.cli_path,
            "-p",
            "--output-format",
            "json",
            "--json-schema",
            json.dumps(json_schema),
        ]
        if self.model:
            cmd.extend(["--model", self.model])
        combined_prompt = (
            f"SYSTEM INSTRUCTIONS:\n{system_prompt}\n\n"
            f"USER TASK:\n{user_prompt}\n\n"
            "Return ONLY a valid JSON object matching the schema."
        )
        return await _run_cli_with_stdin(cmd, combined_prompt)
