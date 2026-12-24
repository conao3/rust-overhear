/**
 * Always-on-top caption overlay window designed to sit over video playback.
 *
 * Displays only the recent spoken utterances and translation without Studio
 * management chrome; clicking any word opens the dictionary while pinning both
 * lines and the translation row to the active snapshot.
 */
import { useQuery, useSubscription } from "@apollo/client/react";
import { useCallback, useMemo, useState } from "react";

import { TranslateAction } from "./components/TranslateAction";
import { SegmentWords } from "./components/SegmentWords";
import {
  selectCaptionWindowView,
  type CaptionWindowSnapshot,
} from "./lib/captionPin";
import { insertRecentSegment } from "./lib/history";
import { SEGMENTS, SEGMENT_UPDATES, TRANSLATION_ENGINES } from "./lib/queries";
import { useTranslationRequests } from "./lib/translation";
import type { Segment, TranslationEngineInfo } from "./lib/types";

const RECENT_LIMIT = 2;

export function CaptionWindow() {
  const translationRequests = useTranslationRequests();
  const [pinned, setPinned] = useState<{
    source: "previous" | "current";
    snapshot: CaptionWindowSnapshot;
  } | null>(null);

  const { data: engineData } = useQuery<{
    translationEngines: TranslationEngineInfo[];
  }>(TRANSLATION_ENGINES, {
    // Poll periodically because default-engine changes made in Studio live in a separate webview cache.
    pollInterval: 10_000,
  });
  const defaultEngine = engineData?.translationEngines.find(
    (e) => e.isDefault,
  )?.id;
  const canTranslate = defaultEngine !== undefined && defaultEngine !== "none";
  const { data } = useQuery<{ segments: Segment[] }>(SEGMENTS, {
    variables: { limit: RECENT_LIMIT },
  });

  // In-place revisions are absorbed by normalized Segment cache entries;
  // only newly discovered IDs need to be inserted into the query list.
  useSubscription<{ segmentUpdates: Segment }>(SEGMENT_UPDATES, {
    ignoreResults: true,
    onData: ({ data: incoming, client }) => {
      const segment = incoming.data?.segmentUpdates;
      if (!segment) return;
      client.cache.updateQuery<{ segments: Segment[] }>(
        { query: SEGMENTS, variables: { limit: RECENT_LIMIT } },
        (prev) => {
          const list = prev?.segments ?? [];
          const segments = insertRecentSegment(list, segment, RECENT_LIMIT);
          return segments === list ? prev : { segments };
        },
      );
    },
  });

  const segments = useMemo(() => data?.segments ?? [], [data]);
  const view = useMemo(
    () => selectCaptionWindowView(segments, pinned?.snapshot ?? null),
    [segments, pinned],
  );

  const handlePreviousPin = useCallback(
    (segment: Segment | null) => {
      setPinned((prev) =>
        segment
          ? {
              source: "previous",
              snapshot:
                prev?.snapshot ?? selectCaptionWindowView(segments, null),
            }
          : prev?.source === "previous"
            ? null
            : prev,
      );
    },
    [segments],
  );

  const handleCurrentPin = useCallback(
    (segment: Segment | null) => {
      setPinned((prev) =>
        segment
          ? {
              source: "current",
              snapshot:
                prev?.snapshot ?? selectCaptionWindowView(segments, null),
            }
          : prev?.source === "current"
            ? null
            : prev,
      );
    },
    [segments],
  );

  const { current, previous } = view;
  const translation = current?.translations.at(-1);

  return (
    <div className="flex h-full flex-col overflow-hidden rounded-xl bg-surface ring-1 ring-white/10">
      {/* Drag handle for moving the frameless overlay window. */}
      <div
        data-tauri-drag-region
        className="flex h-5 shrink-0 cursor-move items-center justify-center"
      >
        <div className="h-1 w-10 rounded-full bg-white/20" />
      </div>

      <div className="caption-content flex min-h-0 flex-1 flex-col overflow-y-auto px-6 pb-4">
        <div className="flex w-full shrink-0 flex-col gap-1">
          {previous && (
            <p className="w-full text-2xl leading-snug font-medium text-ink-muted">
              <SegmentWords
                segment={previous}
                onPinChange={handlePreviousPin}
              />
            </p>
          )}

          {current ? (
            <>
              <p className="w-full text-2xl leading-snug font-medium">
                <SegmentWords
                  segment={current}
                  onPinChange={handleCurrentPin}
                />
              </p>
              {translation ? (
                <p className="max-w-full truncate text-base text-ink-muted">
                  {translation.text}
                </p>
              ) : (
                <TranslateAction
                  segment={current}
                  translating={translationRequests.isPending(current)}
                  canTranslate={canTranslate}
                  onTranslate={translationRequests.request}
                />
              )}
            </>
          ) : (
            <p className="text-center text-sm text-ink-muted">
              Waiting for audio…
            </p>
          )}
        </div>
      </div>
    </div>
  );
}
