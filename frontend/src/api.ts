import { invoke } from "@tauri-apps/api/core";
import type {
  AppSettings,
  Book,
  BookSummaryResponse,
  ChapterMeta,
  EntitiesResponse,
  EntityDetail,
  ProviderInfo,
  ServerInfo,
} from "./types";

declare global {
  interface Window {
    __TAURI_INTERNALS__?: unknown;
  }
}

export function isTauri(): boolean {
  return typeof window !== "undefined" && Boolean(window.__TAURI_INTERNALS__);
}

let cachedBaseUrl: string | null = null;

export async function getApiBase(): Promise<string> {
  if (cachedBaseUrl !== null) return cachedBaseUrl;
  if (isTauri()) {
    try {
      cachedBaseUrl = await invoke<string>("get_api_base_url");
      return cachedBaseUrl;
    } catch {
      cachedBaseUrl = "http://127.0.0.1:8000";
      return cachedBaseUrl;
    }
  }
  cachedBaseUrl = "";
  return cachedBaseUrl;
}

export function resolveAssetUrl(base: string, path: string | null): string | null {
  if (!path) return null;
  if (path.startsWith("http://") || path.startsWith("https://")) return path;
  return `${base}${path}`;
}

async function apiFetch<T>(path: string, init?: RequestInit): Promise<T> {
  const base = await getApiBase();
  const resp = await fetch(`${base}${path}`, init);
  if (!resp.ok) {
    let msg = `Request failed (${resp.status})`;
    try {
      const err = await resp.json();
      if (err?.detail) msg = String(err.detail);
    } catch {
      // ignore
    }
    throw new Error(msg);
  }
  return resp.json() as Promise<T>;
}

export const api = {
  getServerInfo: () => apiFetch<ServerInfo>("/api/server-info"),
  getSettings: () => apiFetch<AppSettings>("/api/settings"),
  updateSettings: (patch: Partial<AppSettings>) =>
    apiFetch<{ settings: AppSettings; restart_required: boolean }>("/api/settings", {
      method: "PUT",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(patch),
    }),
  openDataDir: () => invoke<void>("open_data_dir"),

  getProviders: () => apiFetch<{ providers: ProviderInfo[] }>("/api/providers"),
  listBooks: () => apiFetch<{ books: Book[] }>("/api/books"),
  getBook: (bookId: string) =>
    apiFetch<{ book: Book; chapters: ChapterMeta[] }>(`/api/books/${bookId}`),
  deleteBook: (bookId: string) =>
    apiFetch<{ deleted: boolean }>(`/api/books/${bookId}`, { method: "DELETE" }),

  uploadBook: async (formData: FormData) =>
    apiFetch<{ book: Book }>("/api/books/upload", {
      method: "POST",
      body: formData,
    }),

  importBookFromPath: (payload: {
    file_path: string;
    provider_name: string;
    model_name: string;
    previous_book_id?: string | null;
    series_name?: string | null;
    auto_start: boolean;
  }) =>
    apiFetch<{ book: Book }>("/api/books/import-path", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(payload),
    }),

  startGeneration: (bookId: string, provider_name?: string, model_name?: string) =>
    apiFetch<{ started: boolean; is_running: boolean }>(`/api/books/${bookId}/generate`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ provider_name, model_name }),
    }),

  pauseGeneration: (bookId: string) =>
    apiFetch<{ pause_requested: boolean }>(`/api/books/${bookId}/pause`, {
      method: "POST",
    }),

  setProgress: (bookId: string, completed_chapter: number) =>
    apiFetch<{ completed_chapter: number }>(`/api/books/${bookId}/progress`, {
      method: "PUT",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ completed_chapter }),
    }),

  getSummary: (bookId: string, upTo?: number) => {
    const qs = upTo !== undefined ? `?up_to=${upTo}` : "";
    return apiFetch<BookSummaryResponse>(`/api/books/${bookId}/summary${qs}`);
  },

  getEntities: (
    bookId: string,
    opts: { upTo?: number; includeMinor?: boolean; category?: string; q?: string }
  ) => {
    const params = new URLSearchParams();
    if (opts.upTo !== undefined) params.set("up_to", String(opts.upTo));
    params.set("include_minor", String(Boolean(opts.includeMinor)));
    if (opts.category) params.set("category", opts.category);
    if (opts.q) params.set("q", opts.q);
    return apiFetch<EntitiesResponse>(`/api/books/${bookId}/entities?${params.toString()}`);
  },

  getEntityDetail: (bookId: string, entityId: string, upTo?: number) => {
    const qs = upTo !== undefined ? `?up_to=${upTo}` : "";
    return apiFetch<{ entity: EntityDetail }>(
      `/api/books/${bookId}/entities/${encodeURIComponent(entityId)}${qs}`
    );
  },

  getExportUrl: async (bookId: string, format: "json" | "sqlite") => {
    const base = await getApiBase();
    return `${base}/api/books/${bookId}/export?format=${format}`;
  },

  exportBookSidecar: (bookId: string, format: "json" | "sqlite", outputPath: string) =>
    invoke<string>("export_book_sidecar", { bookId, format, outputPath }),
};
