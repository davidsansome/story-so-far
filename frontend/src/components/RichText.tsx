import React from "react";

interface RichTextProps {
  text: string;
  onEntityClick: (entityId: string) => void;
}

const TAG_RE = /\[\[([^\[\]]+)\]\]/g;

export const RichText: React.FC<RichTextProps> = ({ text, onEntityClick }) => {
  if (!text) return null;

  const nodes: React.ReactNode[] = [];
  let lastIdx = 0;
  let match: RegExpExecArray | null;
  TAG_RE.lastIndex = 0;

  while ((match = TAG_RE.exec(text)) !== null) {
    if (match.index > lastIdx) {
      nodes.push(text.slice(lastIdx, match.index));
    }
    const inner = match[1].trim();
    const pipe = inner.indexOf("|");
    if (pipe !== -1) {
      const entityId = inner.slice(0, pipe).trim();
      const label = inner.slice(pipe + 1).trim();
      nodes.push(
        <button
          key={`${entityId}-${match.index}`}
          type="button"
          className="entity-link"
          onClick={(e) => {
            e.stopPropagation();
            onEntityClick(entityId);
          }}
        >
          {label}
        </button>
      );
    } else {
      nodes.push(inner);
    }
    lastIdx = match.index + match[0].length;
  }

  if (lastIdx < text.length) {
    nodes.push(text.slice(lastIdx));
  }

  return <>{nodes}</>;
};
