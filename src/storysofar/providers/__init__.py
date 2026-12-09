from __future__ import annotations

import asyncio
from typing import Any

from storysofar.config import settings
from storysofar.providers.base import LLMProvider, ProviderError
from storysofar.providers.cli_providers import (
    AgyCLIProvider,
    ClaudeCLIProvider,
    is_cli_available,
    list_agy_models,
    list_claude_models,
)
from storysofar.providers.ollama import OllamaProvider, list_ollama_models


def create_provider(provider_name: str, model_name: str = "") -> LLMProvider:
    key = provider_name.strip().lower()
    if key == "ollama":
        return OllamaProvider(model=model_name or None)
    if key in ("claude_cli", "claude"):
        return ClaudeCLIProvider(model=model_name or None)
    if key in ("agy_cli", "agy", "gemini"):
        return AgyCLIProvider(model=model_name or None)
    raise ValueError(f"Unknown provider: {provider_name}")


async def detect_providers() -> list[dict[str, Any]]:
    claude_ok = is_cli_available(settings.claude_cli_path)
    agy_ok = is_cli_available(settings.agy_cli_path)

    (ollama_ok, ollama_raw_models), claude_models, agy_models = await asyncio.gather(
        list_ollama_models(),
        list_claude_models() if claude_ok else asyncio.sleep(0, result=[]),
        list_agy_models() if agy_ok else asyncio.sleep(0, result=[]),
    )

    ollama_models = [{"id": m, "label": m} for m in ollama_raw_models]

    return [
        {
            "id": "ollama",
            "label": "Ollama (Local)",
            "available": ollama_ok and len(ollama_models) > 0,
            "reason": None if (ollama_ok and ollama_models) else ("No models pulled" if ollama_ok else "Not running"),
            "models": ollama_models,
            "default_model": ollama_raw_models[0] if ollama_raw_models else settings.default_ollama_model,
        },
        {
            "id": "claude_cli",
            "label": "Claude Code CLI (Subscription)",
            "available": claude_ok,
            "reason": None if claude_ok else "Not installed",
            "models": claude_models,
            "default_model": settings.default_claude_model,
        },
        {
            "id": "agy_cli",
            "label": "Antigravity CLI (Gemini Subscription)",
            "available": agy_ok,
            "reason": None if agy_ok else "Not installed",
            "models": agy_models,
            "default_model": settings.default_agy_model,
        },
    ]


__all__ = [
    "LLMProvider",
    "ProviderError",
    "OllamaProvider",
    "ClaudeCLIProvider",
    "AgyCLIProvider",
    "create_provider",
    "detect_providers",
]
