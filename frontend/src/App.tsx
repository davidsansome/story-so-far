import React, { useCallback, useEffect, useState } from "react";
import { BookOpen, Plus, Settings, Wifi } from "lucide-react";
import { api, getApiBase, resolveAssetUrl } from "./api";
import { AddBookModal } from "./components/AddBookModal";
import { BookView } from "./components/BookView";
import { SettingsModal } from "./components/SettingsModal";
import type { Book, ProviderInfo, ServerInfo } from "./types";

export const App: React.FC = () => {
  const [apiBase, setApiBase] = useState("");
  const [books, setBooks] = useState<Book[]>([]);
  const [booksLoaded, setBooksLoaded] = useState(false);
  const [providers, setProviders] = useState<ProviderInfo[]>([]);
  const [serverInfo, setServerInfo] = useState<ServerInfo | null>(null);
  const [selectedBookId, setSelectedBookId] = useState<string | null>(null);
  const [showAddModal, setShowAddModal] = useState(false);
  const [showSettingsModal, setShowSettingsModal] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const refreshBooks = useCallback(async () => {
    try {
      const base = await getApiBase();
      setApiBase(base);
      const booksRes = await api.listBooks();
      setBooks(booksRes.books);
      setBooksLoaded(true);
      setError(null);
    } catch (e) {
      setBooksLoaded(true);
      setError(e instanceof Error ? e.message : String(e));
    }
  }, []);

  const refreshMetadata = useCallback(async () => {
    await getApiBase();
    api
      .getServerInfo()
      .then((infoRes) => setServerInfo(infoRes))
      .catch(() => {});
    api
      .getProviders()
      .then((provRes) => setProviders(provRes.providers))
      .catch(() => {});
  }, []);

  const refreshAll = useCallback(() => {
    void refreshBooks();
    void refreshMetadata();
  }, [refreshBooks, refreshMetadata]);

  useEffect(() => {
    refreshAll();
  }, [refreshAll]);

  // Poll library while any book is generating
  useEffect(() => {
    const anyRunning = books.some((b) => b.is_running || b.status === "processing");
    if (!anyRunning || selectedBookId) return;
    const timer = setInterval(() => {
      api
        .listBooks()
        .then((r) => setBooks(r.books))
        .catch(() => {});
    }, 3500);
    return () => clearInterval(timer);
  }, [books, selectedBookId]);

  const primaryLanUrl = serverInfo?.lan_urls?.[0];

  return (
    <>
      <header className="topbar">
        <div className="topbar-inner">
          <button
            type="button"
            className="brand"
            onClick={() => {
              setSelectedBookId(null);
              void refreshBooks();
            }}
          >
            <span className="brand-badge">
              <BookOpen size={17} />
            </span>
            StorySoFar
          </button>

          <div className="topbar-actions">
            {primaryLanUrl && (
              <button
                type="button"
                className="sync-pill"
                onClick={() => setShowSettingsModal(true)}
                title="KOReader Wi-Fi Sync Server"
              >
                <span className="sync-dot" />
                <Wifi size={13} />
                {primaryLanUrl.replace(/^http:\/\//, "")}
              </button>
            )}
            <button
              type="button"
              className="btn btn-secondary"
              onClick={() => setShowSettingsModal(true)}
              title="Settings & KOReader Sync"
            >
              <Settings size={15} /> Settings
            </button>
            <button
              type="button"
              className="btn btn-primary"
              onClick={() => setShowAddModal(true)}
            >
              <Plus size={15} /> Add Book
            </button>
          </div>
        </div>
      </header>

      {selectedBookId ? (
        <BookView
          bookId={selectedBookId}
          apiBase={apiBase}
          providers={providers}
          onBack={() => {
            setSelectedBookId(null);
            void refreshBooks();
          }}
          onDeleted={() => {
            setSelectedBookId(null);
            void refreshBooks();
          }}
        />
      ) : (
        <main className="container">
          <div className="section-header">
            <div>
              <h1>Your Library</h1>
              <div className="small muted">
                Zero-spoiler chapter recaps &amp; character/object companions — synced offline to KOReader.
              </div>
            </div>
          </div>

          {error && <div className="error-text" style={{ marginBottom: "1rem" }}>{error}</div>}

          {!booksLoaded ? null : books.length === 0 ? (
            <div className="empty-state">
              <BookOpen size={40} color="var(--accent)" />
              <h2>No books yet</h2>
              <p className="muted">
                Import a DRM-free <code>.epub</code>, <code>.kfx</code>, or <code>.kfx-zip</code> ebook
                to generate spoiler-free recaps and character guides chapter by chapter.
              </p>
              <button
                type="button"
                className="btn btn-primary"
                onClick={() => setShowAddModal(true)}
              >
                <Plus size={16} /> Add Your First Book
              </button>
            </div>
          ) : (
            <div className="book-grid">
              {books.map((book) => {
                const coverUrl = resolveAssetUrl(apiBase, book.cover_path);
                const pct =
                  book.total_story_chapters > 0
                    ? Math.round((book.generated_chapters / book.total_story_chapters) * 100)
                    : 0;
                return (
                  <button
                    key={book.id}
                    type="button"
                    className="book-card"
                    onClick={() => setSelectedBookId(book.id)}
                  >
                    {coverUrl ? (
                      <img src={coverUrl} alt={book.title} className="book-cover" />
                    ) : (
                      <div className="book-cover-placeholder">
                        <BookOpen size={24} />
                      </div>
                    )}
                    <div className="book-card-body">
                      <div className="book-card-title">{book.title}</div>
                      <div className="book-card-author">{book.author}</div>
                      {book.series_name && (
                        <span className="book-series-tag">
                          {book.series_name}
                          {book.series_order ? ` #${book.series_order}` : ""}
                        </span>
                      )}
                      <div className="progress-bar">
                        <div className="progress-fill" style={{ width: `${pct}%` }} />
                      </div>
                      <div className="book-card-meta">
                        <span>
                          {book.generated_chapters}/{book.total_story_chapters} ch
                        </span>
                        <span
                          className={`status-badge status-${book.is_running ? "processing" : book.status}`}
                        >
                          {book.is_running ? "Generating" : book.status}
                        </span>
                      </div>
                    </div>
                  </button>
                );
              })}
            </div>
          )}
        </main>
      )}

      {showAddModal && (
        <AddBookModal
          books={books}
          providers={providers}
          onClose={() => setShowAddModal(false)}
          onAdded={(book) => {
            setShowAddModal(false);
            void refreshBooks();
            setSelectedBookId(book.id);
          }}
        />
      )}

      {showSettingsModal && (
        <SettingsModal
          serverInfo={serverInfo}
          onClose={() => setShowSettingsModal(false)}
          onSaved={refreshAll}
        />
      )}
    </>
  );
};
