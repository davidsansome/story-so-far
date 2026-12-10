import React, { useEffect, useState } from "react";
import { open as openFileDialog } from "@tauri-apps/plugin-dialog";
import { FileUp, X } from "lucide-react";
import { api, isTauri } from "../api";
import type { Book, ProviderInfo } from "../types";

interface AddBookModalProps {
  books: Book[];
  providers: ProviderInfo[];
  onClose: () => void;
  onAdded: (book: Book) => void;
}

export const AddBookModal: React.FC<AddBookModalProps> = ({
  books,
  providers,
  onClose,
  onAdded,
}) => {
  const firstAvailable = providers.find((p) => p.available) ?? providers[0];
  const [providerId, setProviderId] = useState(firstAvailable?.id ?? "ollama");
  const [modelId, setModelId] = useState(firstAvailable?.default_model ?? "");
  const [providerInitialized, setProviderInitialized] = useState(providers.length > 0);
  const [previousBookId, setPreviousBookId] = useState("");
  const [seriesName, setSeriesName] = useState("");
  const [autoStart, setAutoStart] = useState(true);
  const [selectedPath, setSelectedPath] = useState<string | null>(null);
  const [selectedFile, setSelectedFile] = useState<File | null>(null);
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const activeProvider = providers.find((p) => p.id === providerId);

  useEffect(() => {
    if (!providerInitialized && providers.length > 0) {
      const next = providers.find((p) => p.available) ?? providers[0];
      if (next) {
        setProviderId(next.id);
        setModelId(next.default_model ?? next.models[0]?.id ?? "");
      }
      setProviderInitialized(true);
    }
  }, [providers, providerInitialized]);

  useEffect(() => {
    if (activeProvider) {
      setModelId(activeProvider.default_model ?? activeProvider.models[0]?.id ?? "");
    }
  }, [providerId]);

  const handlePickNative = async () => {
    try {
      const picked = await openFileDialog({
        multiple: false,
        title: "Choose an EPUB, KFX, or KFX-ZIP ebook",
        filters: [
          { name: "Ebooks", extensions: ["epub", "kfx", "kfx-zip"] },
        ],
      });
      if (typeof picked === "string") {
        setSelectedPath(picked);
        setSelectedFile(null);
        setError(null);
      }
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  };

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    setError(null);

    if (!selectedPath && !selectedFile) {
      setError("Please select an .epub, .kfx, or .kfx-zip file.");
      return;
    }

    setSubmitting(true);
    try {
      let res: { book: Book };
      if (selectedPath) {
        res = await api.importBookFromPath({
          file_path: selectedPath,
          provider_name: providerId,
          model_name: modelId,
          previous_book_id: previousBookId || null,
          series_name: seriesName.trim() || null,
          auto_start: autoStart,
        });
      } else {
        const fd = new FormData();
        fd.append("file", selectedFile!);
        fd.append("provider_name", providerId);
        fd.append("model_name", modelId);
        if (previousBookId) fd.append("previous_book_id", previousBookId);
        if (seriesName.trim()) fd.append("series_name", seriesName.trim());
        fd.append("auto_start", String(autoStart));
        res = await api.uploadBook(fd);
      }
      onAdded(res.book);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setSubmitting(false);
    }
  };

  const pickedFileName = selectedPath
    ? selectedPath.split(/[\\/]/).pop()
    : selectedFile?.name;

  return (
    <div className="overlay" onClick={onClose}>
      <div className="modal" onClick={(e) => e.stopPropagation()}>
        <div className="modal-header">
          <h2>Add Ebook</h2>
          <button type="button" className="btn btn-icon" onClick={onClose}>
            <X size={16} />
          </button>
        </div>

        <form onSubmit={handleSubmit}>
          <div className="form-group">
            <label>Ebook File (.epub, .kfx, .kfx-zip)</label>
            {isTauri() ? (
              <div style={{ display: "flex", gap: "0.55rem", alignItems: "center" }}>
                <button
                  type="button"
                  className="btn btn-secondary"
                  onClick={handlePickNative}
                >
                  <FileUp size={15} /> Choose File...
                </button>
                <span className="small muted" style={{ overflow: "hidden", textOverflow: "ellipsis" }}>
                  {pickedFileName || "No file chosen"}
                </span>
              </div>
            ) : (
              <input
                type="file"
                className="input"
                accept=".epub,.kfx,.kfx-zip"
                onChange={(e) => {
                  setSelectedFile(e.target.files?.[0] ?? null);
                  setSelectedPath(null);
                }}
              />
            )}
          </div>

          <div className="form-row">
            <div className="form-group">
              <label>AI Provider</label>
              <select
                className="select"
                value={providerId}
                onChange={(e) => setProviderId(e.target.value)}
              >
                {providers.map((p) => (
                  <option key={p.id} value={p.id} disabled={!p.available}>
                    {p.label} {!p.available ? "(unavailable)" : ""}
                  </option>
                ))}
              </select>
            </div>

            <div className="form-group">
              <label>Model</label>
              {activeProvider && activeProvider.models.length > 0 ? (
                <select
                  className="select"
                  value={modelId}
                  onChange={(e) => setModelId(e.target.value)}
                >
                  {activeProvider.models.map((m) => (
                    <option key={m.id || "__default"} value={m.id}>
                      {m.label}
                    </option>
                  ))}
                </select>
              ) : (
                <input
                  className="input"
                  value={modelId}
                  onChange={(e) => setModelId(e.target.value)}
                  placeholder="Model name"
                />
              )}
            </div>
          </div>

          <div className="form-row">
            <div className="form-group">
              <label>Continue from previous book (optional)</label>
              <select
                className="select"
                value={previousBookId}
                onChange={(e) => setPreviousBookId(e.target.value)}
              >
                <option value="">None (Standalone / Book 1)</option>
                {books.map((b) => (
                  <option key={b.id} value={b.id}>
                    {b.title} ({b.generated_chapters}/{b.total_story_chapters} ch)
                  </option>
                ))}
              </select>
            </div>

            <div className="form-group">
              <label>Series Name Override (optional)</label>
              <input
                className="input"
                value={seriesName}
                onChange={(e) => setSeriesName(e.target.value)}
                placeholder="Auto-detected if blank"
              />
            </div>
          </div>

          <label style={{ display: "flex", alignItems: "center", gap: "0.45rem", fontSize: "0.88rem" }}>
            <input
              type="checkbox"
              checked={autoStart}
              onChange={(e) => setAutoStart(e.target.checked)}
            />
            Start generating chapters immediately
          </label>

          {error && <div className="error-text">{error}</div>}

          <div className="modal-footer">
            <button type="button" className="btn btn-ghost" onClick={onClose}>
              Cancel
            </button>
            <button type="submit" className="btn btn-primary" disabled={submitting}>
              {submitting ? "Importing..." : "Add & Generate"}
            </button>
          </div>
        </form>
      </div>
    </div>
  );
};
