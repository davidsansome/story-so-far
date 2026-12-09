import React, { useEffect, useState } from "react";
import { X } from "lucide-react";
import { api } from "../api";
import type { EntityDetail } from "../types";
import { RichText } from "./RichText";

interface EntityDrawerProps {
  bookId: string;
  entityId: string;
  upTo: number;
  onClose: () => void;
  onSelectEntity: (entityId: string) => void;
}

export const EntityDrawer: React.FC<EntityDrawerProps> = ({
  bookId,
  entityId,
  upTo,
  onClose,
  onSelectEntity,
}) => {
  const [detail, setDetail] = useState<EntityDetail | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    setDetail(null);
    setError(null);
    api
      .getEntityDetail(bookId, entityId, upTo)
      .then((res) => setDetail(res.entity))
      .catch((e) => setError(e instanceof Error ? e.message : String(e)));
  }, [bookId, entityId, upTo]);

  return (
    <div className="drawer-overlay" onClick={onClose}>
      <div className="drawer" onClick={(e) => e.stopPropagation()}>
        <div className="modal-header">
          <div>
            <h2>{detail ? detail.canonical_name : "Loading..."}</h2>
            {detail && (
              <div className="small muted">
                {detail.category}
                {detail.subtype ? ` · ${detail.subtype}` : ""} · {detail.prominence}
              </div>
            )}
          </div>
          <button type="button" className="btn btn-icon" onClick={onClose}>
            <X size={16} />
          </button>
        </div>

        {error && <div className="error-text">{error}</div>}

        {detail && (
          <>
            {detail.aliases.length > 0 && (
              <div className="small muted" style={{ marginBottom: "0.85rem" }}>
                <strong>Also known as:</strong> {detail.aliases.join(", ")}
              </div>
            )}

            <div style={{ marginBottom: "1.15rem" }}>
              <div className="small muted" style={{ fontWeight: 600, marginBottom: "0.3rem" }}>
                SUMMARY AS OF CHAPTER {upTo}
              </div>
              <div className="prose" style={{ fontSize: "0.96rem" }}>
                <RichText text={detail.summary_so_far} onEntityClick={onSelectEntity} />
              </div>
              {detail.current_status && (
                <div className="drawer-status">
                  <span className="muted">Status:</span>{" "}
                  <span className="drawer-status-text">
                    <RichText text={detail.current_status} onEntityClick={onSelectEntity} />
                  </span>
                </div>
              )}
            </div>

            <h3 style={{ fontSize: "0.98rem", margin: "0 0 0.75rem" }}>
              Spoiler-Free Timeline
            </h3>
            {detail.timeline.length === 0 ? (
              <p className="small muted">No recorded events up to Chapter {upTo}.</p>
            ) : (
              <div>
                {detail.timeline.map((ev, i) => (
                  <div key={`${ev.book_id}-${ev.story_index}-${i}`} className="timeline-item">
                    <div className="timeline-meta">
                      {ev.book_id !== bookId ? `${ev.book_title} · ` : ""}
                      Ch {ev.story_index}: {ev.chapter_title}
                      {ev.part_title ? ` (${ev.part_title})` : ""}
                    </div>
                    <div className="small">
                      <RichText text={ev.event_text} onEntityClick={onSelectEntity} />
                    </div>
                  </div>
                ))}
              </div>
            )}
          </>
        )}
      </div>
    </div>
  );
};
