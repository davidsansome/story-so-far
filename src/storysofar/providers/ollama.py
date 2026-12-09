from __future__ import annotations

import json
from typing import Any

import httpx

from storysofar.config import settings
from storysofar.providers.base import LLMProvider, ProviderError


class OllamaProvider(LLMProvider):
    name = "ollama"

    def __init__(
        self,
        model: str | None = None,
        base_url: str | None = None,
        chunk_char_limit: int = 18000,
        timeout_seconds: float = 300.0,
    ) -> None:
        self.model = model or settings.default_ollama_model
        self.base_url = (base_url or settings.ollama_base_url).rstrip("/")
        self.chunk_char_limit = chunk_char_limit
        self.timeout_seconds = timeout_seconds

    async def _complete_raw(
        self,
        system_prompt: str,
        user_prompt: str,
        json_schema: dict[str, Any],
    ) -> str:
        payload = {
            "model": self.model,
            "stream": False,
            "format": json_schema,
            "options": {
                "temperature": 0.2,
            },
            "messages": [
                {"role": "system", "content": system_prompt},
                {"role": "user", "content": user_prompt},
            ],
        }
        url = f"{self.base_url}/api/chat"
        try:
            async with httpx.AsyncClient(timeout=self.timeout_seconds) as client:
                resp = await client.post(url, json=payload)
                if resp.status_code >= 400:
                    raise ProviderError(
                        f"Ollama returned HTTP {resp.status_code}: {resp.text[:500]}"
                    )
                body = resp.json()
        except httpx.HTTPError as exc:
            raise ProviderError(
                f"Could not reach Ollama at {self.base_url}. Is Ollama running? ({exc})"
            ) from exc

        msg = body.get("message") or {}
        content = msg.get("content")
        if not isinstance(content, str) or not content.strip():
            raise ProviderError(f"Ollama returned empty content: {json.dumps(body)[:300]}")
        return content


async def list_ollama_models(base_url: str | None = None) -> tuple[bool, list[str]]:
    """Return (is_reachable, [model_names]) for local Ollama."""
    url = f"{(base_url or settings.ollama_base_url).rstrip('/')}/api/tags"
    try:
        async with httpx.AsyncClient(timeout=3.0) as client:
            resp = await client.get(url)
            if resp.status_code != 200:
                return False, []
            data = resp.json()
            models = [m["name"] for m in data.get("models", []) if "name" in m]
            return True, models
    except Exception:
        return False, []
