/**
 * Live caption card inside the Studio window.
 *
 * Renders the current utterance (clickable word tokens), status badge,
 * timestamp, and translation from a single consistent segment snapshot.
 */
import { useCallback, useState } from "react";

import { syncPinnedSegment } from "../lib/captionPin";
import { formatMs } from "../lib/config";
import type { Segment, Token } from "../lib/types";
import { SegmentWords } from "./SegmentWords";
import { TranslateAction } from "./TranslateAction";

type Props = {
  segment: Segment | null;
  onSaveWord?: (segment: Segment, token: Token) => Promise<void>;
  savingWord?: boolean;
  onTranslate: (segment: Segment) => void;
  translating: boolean;
  canTranslate: boolean;
  onPinChange?: (pinned: Segment | null) => void;
};

export function CaptionBar({
  segment,
  onSaveWord,
  savingWord,
  onTranslate,
  translating,
  canTranslate,
  onPinChange,
}: Props) {
  const [localPinned, setLocalPinned] = useState<Segment | null>(null);
  const handlePinChange = useCallback(
    (next: Segment | null) => {
      if (onPinChange) {
        onPinChange(next);
      } else {
        setLocalPinned(next);
      }
    },
    [onPinChange],
  );

  const displayed =
    !onPinChange && localPinned
      ? syncPinnedSegment(localPinned, segment ? [segment] : [])
      : segment;

  if (!displayed) {
    return (
      <div className="flex h-32 items-center justify-center text-ink-muted">
        Waiting for audio…
      </div>
    );
  }

  const translation = displayed.translations.at(-1);

  return (
    <div className="rounded-xl bg-surface-raised/70 p-5 shadow-lg ring-1 ring-white/5">
      <div className="mb-2 flex items-center gap-2 text-xs text-ink-muted">
        <span
          className={
            displayed.status === "FINAL"
              ? "rounded bg-accent/25 px-1.5 py-0.5"
              : "rounded bg-white/10 px-1.5 py-0.5 animate-pulse"
          }
        >
          {displayed.status === "FINAL" ? "Final" : "Listening"}
        </span>
        <span>{formatMs(displayed.startMs)}</span>
      </div>

      <p className="text-2xl leading-relaxed font-medium">
        <SegmentWords
          segment={displayed}
          onSaveWord={onSaveWord}
          savingWord={savingWord}
          onPinChange={handlePinChange}
        />
      </p>

      {translation ? (
        <p className="mt-3 text-lg text-ink-muted">
          {translation.text}
          {translation.fallbackFrom && (
            <span className="ml-2 text-xs">
              ({translation.fallbackFrom} was unavailable; used{" "}
              {translation.engineId})
            </span>
          )}
        </p>
      ) : (
        <TranslateAction
          segment={displayed}
          translating={translating}
          canTranslate={canTranslate}
          onTranslate={onTranslate}
          className="mt-3"
        />
      )}
    </div>
  );
}
