import React, { useEffect, useState } from "react";
import { Check, Copy, FolderOpen, X } from "lucide-react";
import { api, isTauri } from "../api";
import type { AppSettings, ServerInfo } from "../types";

interface SettingsModalProps {
  serverInfo: ServerInfo | null;
  onClose: () => void;
  onSaved: () => void;
}

export const SettingsModal: React.FC<SettingsModalProps> = ({
  serverInfo,
  onClose,
  onSaved,
}) => {
  const [settings, setSettings] = useState<AppSettings | null>(null);
  const [copiedUrl, setCopiedUrl] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  const [message, setMessage] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    api.getSettings().then(setSettings).catch((e) => setError(String(e)));
  }, []);

  const handleCopy = async (url: string) => {
    try {
      await navigator.clipboard.writeText(url);
      setCopiedUrl(url);
      setTimeout(() => setCopiedUrl(null), 1800);
    } catch {
      // ignore
    }
  };

  const handleSave = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!settings) return;
    setSaving(true);
    setError(null);
    setMessage(null);
    try {
      const res = await api.updateSettings(settings);
      setSettings(res.settings);
      setMessage(
        res.restart_required
          ? "Settings saved. Restart StorySoFar to apply data directory or server host/port changes."
          : "Settings saved."
      );
      onSaved();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setSaving(false);
    }
  };

  return (
    <div className="overlay" onClick={onClose}>
      <div className="modal" onClick={(e) => e.stopPropagation()}>
        <div className="modal-header">
          <h2>Settings &amp; KOReader Sync</h2>
          <button type="button" className="btn btn-icon" onClick={onClose}>
            <X size={16} />
          </button>
        </div>

        {serverInfo && (
          <div className="form-group">
            <label>KOReader Sync Server URL (LAN)</label>
            <div style={{ display: "flex", flexDirection: "column", gap: "0.4rem" }}>
              {serverInfo.lan_urls.map((url) => (
                <div key={url} className="code-box">
                  <span>{url}</span>
                  <button
                    type="button"
                    className="btn btn-ghost"
                    style={{ padding: "0.25rem 0.55rem", fontSize: "0.8rem" }}
                    onClick={() => handleCopy(url)}
                  >
                    {copiedUrl === url ? <Check size={14} /> : <Copy size={14} />}
                    {copiedUrl === url ? "Copied" : "Copy"}
                  </button>
                </div>
              ))}
            </div>
            <div className="small muted" style={{ marginTop: "0.35rem" }}>
              In KOReader: <strong>Tools → StorySoFar → Server URL...</strong>
            </div>
          </div>
        )}

        {settings && (
          <form onSubmit={handleSave}>
            <div className="form-group">
              <label>Data Directory (SQLite DB, uploads, covers, exports)</label>
              <div style={{ display: "flex", gap: "0.45rem" }}>
                <input
                  className="input"
                  value={settings.data_dir}
                  onChange={(e) => setSettings({ ...settings, data_dir: e.target.value })}
                />
                {isTauri() && (
                  <button
                    type="button"
                    className="btn btn-secondary"
                    title="Open Data Folder"
                    onClick={() => api.openDataDir()}
                  >
                    <FolderOpen size={15} />
                  </button>
                )}
              </div>
            </div>

            <div className="form-row">
              <div className="form-group">
                <label>Server Bind Host</label>
                <input
                  className="input"
                  value={settings.server_host}
                  onChange={(e) => setSettings({ ...settings, server_host: e.target.value })}
                />
              </div>
              <div className="form-group">
                <label>Server Port</label>
                <input
                  type="number"
                  className="input"
                  value={settings.server_port}
                  onChange={(e) =>
                    setSettings({ ...settings, server_port: Number(e.target.value) || 8000 })
                  }
                />
              </div>
            </div>

            <div className="form-group">
              <label>Ollama Base URL</label>
              <input
                className="input"
                value={settings.ollama_base_url}
                onChange={(e) => setSettings({ ...settings, ollama_base_url: e.target.value })}
              />
            </div>

            <div className="form-row">
              <div className="form-group">
                <label>Claude CLI Path</label>
                <input
                  className="input"
                  value={settings.claude_cli_path}
                  onChange={(e) => setSettings({ ...settings, claude_cli_path: e.target.value })}
                />
              </div>
              <div className="form-group">
                <label>Antigravity (agy) CLI Path</label>
                <input
                  className="input"
                  value={settings.agy_cli_path}
                  onChange={(e) => setSettings({ ...settings, agy_cli_path: e.target.value })}
                />
              </div>
            </div>

            <div className="form-group">
              <label>Optional Sync Bearer Token (leave blank for open LAN sync)</label>
              <input
                className="input"
                value={settings.api_token}
                onChange={(e) => setSettings({ ...settings, api_token: e.target.value })}
                placeholder="Disabled when empty"
              />
            </div>

            <label style={{ display: "flex", alignItems: "center", gap: "0.45rem", fontSize: "0.88rem" }}>
              <input
                type="checkbox"
                checked={settings.close_to_tray}
                onChange={(e) => setSettings({ ...settings, close_to_tray: e.target.checked })}
              />
              Minimize to system tray on close (keeps KOReader sync &amp; generation running)
            </label>

            {error && <div className="error-text">{error}</div>}
            {message && <div className="success-text">{message}</div>}

            <div className="modal-footer">
              <button type="button" className="btn btn-ghost" onClick={onClose}>
                Close
              </button>
              <button type="submit" className="btn btn-primary" disabled={saving}>
                {saving ? "Saving..." : "Save Settings"}
              </button>
            </div>
          </form>
        )}
      </div>
    </div>
  );
};
