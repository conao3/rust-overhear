/**
 * Snapshot selection helpers that keep displayed captions, timestamps, status
 * badges, translations, and adjacent rows consistent while a dictionary
 * popover is open.
 */
import type { Segment } from "./types";

export type CaptionWindowSnapshot = {
  current: Segment | null;
  previous: Segment | null;
};

/**
 * Keep a pinned segment's word tokens and timestamp frozen while allowing
 * status and translation updates for the exact same source text to flow in.
 */
export function syncPinnedSegment(
  pinned: Segment,
  liveSegments: readonly Segment[],
): Segment {
  const live = liveSegments.find((segment) => segment.id === pinned.id);
  if (!live || live.sourceText !== pinned.sourceText) {
    return pinned;
  }
  if (
    live.status === pinned.status &&
    live.endMs === pinned.endMs &&
    live.translations === pinned.translations &&
    live.translationError === pinned.translationError
  ) {
    return pinned;
  }
  return {
    ...pinned,
    status: live.status,
    endMs: live.endMs,
    translations: live.translations,
    translationError: live.translationError,
  };
}

/**
 * Select the active `CaptionBar` segment and `SegmentHistory` rows for Studio.
 *
 * When `pinnedCaption` is active, `CaptionBar` stays locked on that segment and
 * `history` only shows older utterances so the pinned sentence never appears
 * simultaneously in both `CaptionBar` and `SegmentHistory`.
 */
export function selectStudioView(
  segments: readonly Segment[],
  pinnedCaption: Segment | null,
  pinnedHistory: Segment | null = null,
): { caption: Segment | null; history: Segment[] } {
  const caption = pinnedCaption
    ? syncPinnedSegment(pinnedCaption, segments)
    : (segments.at(-1) ?? null);

  let history: Segment[];
  if (pinnedCaption) {
    const pinnedId = BigInt(pinnedCaption.id);
    history = segments
      .filter((segment) => BigInt(segment.id) < pinnedId)
      .reverse();
  } else {
    history = segments.slice(0, -1).reverse();
  }

  if (pinnedHistory && caption?.id !== pinnedHistory.id) {
    const synced = syncPinnedSegment(pinnedHistory, segments);
    const existingIndex = history.findIndex(
      (segment) => segment.id === pinnedHistory.id,
    );
    if (existingIndex >= 0) {
      if (history[existingIndex] !== synced) {
        history = [
          ...history.slice(0, existingIndex),
          synced,
          ...history.slice(existingIndex + 1),
        ];
      }
    } else {
      const targetId = BigInt(synced.id);
      const insertAt = history.findIndex(
        (segment) => BigInt(segment.id) < targetId,
      );
      history =
        insertAt < 0
          ? [...history, synced]
          : [
              ...history.slice(0, insertAt),
              synced,
              ...history.slice(insertAt),
            ];
    }
  }

  return { caption, history };
}

/**
 * Select `current` and `previous` lines for the overlay `CaptionWindow`.
 *
 * When a dictionary popover is open on either line, both lines and the
 * translation row stay pinned to the snapshot captured when the popover opened.
 */
export function selectCaptionWindowView(
  segments: readonly Segment[],
  pinned: CaptionWindowSnapshot | null,
): CaptionWindowSnapshot {
  if (!pinned) {
    return {
      current: segments.at(-1) ?? null,
      previous: segments.length > 1 ? (segments.at(-2) ?? null) : null,
    };
  }
  return {
    current: pinned.current
      ? syncPinnedSegment(pinned.current, segments)
      : null,
    previous: pinned.previous
      ? syncPinnedSegment(pinned.previous, segments)
      : null,
  };
}
