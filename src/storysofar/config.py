from __future__ import annotations

import os
from pathlib import Path
from pydantic import BaseModel


class Settings(BaseModel):
    data_dir: Path = Path(os.getenv("STORYSOFAR_DATA_DIR", "data"))
    ollama_base_url: str = os.getenv("OLLAMA_BASE_URL", "http://localhost:11434")
    default_ollama_model: str = os.getenv("STORYSOFAR_OLLAMA_MODEL", "llama3.1:8b")
    claude_cli_path: str = os.getenv("STORYSOFAR_CLAUDE_CLI", "claude")
    agy_cli_path: str = os.getenv("STORYSOFAR_AGY_CLI", "agy")
    default_claude_model: str = os.getenv("STORYSOFAR_CLAUDE_MODEL", "")
    default_agy_model: str = os.getenv("STORYSOFAR_AGY_MODEL", "")
    # Conservative default character budget per chapter pass before triggering chunking
    default_chunk_char_limit: int = int(os.getenv("STORYSOFAR_CHUNK_CHAR_LIMIT", "24000"))
    # Optional bearer token for /api/sync/* endpoints (disabled when empty)
    api_token: str = os.getenv("STORYSOFAR_API_TOKEN", "")

    @property
    def db_path(self) -> Path:
        return self.data_dir / "storysofar.db"

    @property
    def uploads_dir(self) -> Path:
        return self.data_dir / "uploads"

    @property
    def covers_dir(self) -> Path:
        return self.data_dir / "covers"

    @property
    def exports_dir(self) -> Path:
        return self.data_dir / "exports"

    def ensure_dirs(self) -> None:
        self.data_dir.mkdir(parents=True, exist_ok=True)
        self.uploads_dir.mkdir(parents=True, exist_ok=True)
        self.covers_dir.mkdir(parents=True, exist_ok=True)
        self.exports_dir.mkdir(parents=True, exist_ok=True)


settings = Settings()
