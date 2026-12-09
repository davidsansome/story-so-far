from __future__ import annotations

import asyncio
import json
import re
from abc import ABC, abstractmethod
from typing import Any, Type, TypeVar

from pydantic import BaseModel, ValidationError

T = TypeVar("T", bound=BaseModel)


class ProviderError(Exception):
    """Raised when an LLM provider fails to return a valid response."""


def extract_json_object(raw: str) -> Any:
    """Extract and parse a JSON object from raw LLM or CLI envelope output."""
    text = raw.strip()
    if not text:
        raise ValueError("Empty response from model.")

    # 1. Try direct JSON parse first
    parsed: Any = None
    try:
        parsed = json.loads(text)
    except json.JSONDecodeError:
        # 2. Strip markdown code fences if present
        fence_match = re.search(r"```(?:json)?\s*([\s\S]*?)\s*```", text, re.IGNORECASE)
        if fence_match:
            try:
                parsed = json.loads(fence_match.group(1).strip())
            except json.JSONDecodeError:
                pass
        # 3. Fallback: outermost {...} slice
        if parsed is None:
            start = text.find("{")
            end = text.rfind("}")
            if start != -1 and end != -1 and end > start:
                parsed = json.loads(text[start : end + 1])
            else:
                raise

    # Unwrap common CLI JSON envelopes (Claude CLI / agy CLI)
    if isinstance(parsed, dict):
        if "structured_output" in parsed and isinstance(parsed["structured_output"], dict):
            return parsed["structured_output"]
        if "result" in parsed and "type" in parsed and len(parsed) <= 15:
            inner = parsed["result"]
            if isinstance(inner, dict):
                return inner
            if isinstance(inner, str):
                return extract_json_object(inner)
        if "response" in parsed and isinstance(parsed["response"], str) and "chapter_recap" not in parsed:
            return extract_json_object(parsed["response"])

    return parsed


class LLMProvider(ABC):
    name: str
    model: str
    chunk_char_limit: int = 24000

    @abstractmethod
    async def _complete_raw(
        self,
        system_prompt: str,
        user_prompt: str,
        json_schema: dict[str, Any],
    ) -> str:
        """Execute one model completion and return raw text or JSON envelope."""

    async def generate_structured(
        self,
        system_prompt: str,
        user_prompt: str,
        output_model: Type[T],
        max_retries: int = 2,
    ) -> T:
        schema = output_model.model_json_schema()
        current_prompt = user_prompt
        last_err: Optional[Exception] = None

        for attempt in range(max_retries + 1):
            try:
                raw = await self._complete_raw(system_prompt, current_prompt, schema)
                data = extract_json_object(raw)
                return output_model.model_validate(data)
            except (json.JSONDecodeError, ValueError, ValidationError) as exc:
                last_err = exc
                if attempt < max_retries:
                    current_prompt = (
                        f"{user_prompt}\n\n"
                        f"PREVIOUS ATTEMPT FAILED JSON/SCHEMA VALIDATION WITH ERROR:\n{exc}\n"
                        "Return ONLY a single valid JSON object matching the required schema, with no extra prose."
                    )
                    await asyncio.sleep(0.5 * (attempt + 1))
            except ProviderError as exc:
                last_err = exc
                if attempt < max_retries:
                    await asyncio.sleep(1.5 * (attempt + 1))
                else:
                    raise

        raise ProviderError(
            f"{self.name} failed to produce valid {output_model.__name__} after {max_retries + 1} attempts: {last_err}"
        )


from typing import Optional  # noqa: E402
