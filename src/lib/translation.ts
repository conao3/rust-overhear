/**
 * Translation request state for subtitle segments.
 *
 * Tracks pending manual translation requests in a bounded set (max 200 ids)
 * so long-running sessions do not leak memory.
 */
import { useMutation } from "@apollo/client/react";
import { useCallback, useState } from "react";

import { REQUEST_TRANSLATION } from "./queries";
import type { Segment } from "./types";

const MAX_REQUESTED_IDS = 200;

export function useTranslationRequests() {
  const [requested, setRequested] = useState<ReadonlySet<string>>(new Set());
  const [requestTranslation] = useMutation(REQUEST_TRANSLATION);

  const request = useCallback(
    (segment: Segment) => {
      setRequested((prev) => {
        const next = new Set(prev);
        next.delete(segment.id);
        next.add(segment.id);
        while (next.size > MAX_REQUESTED_IDS) {
          const oldest = next.values().next().value;
          if (oldest === undefined) break;
          next.delete(oldest);
        }
        return next;
      });
      void requestTranslation({ variables: { segmentId: segment.id } }).catch(
        () => {
          setRequested((prev) => {
            if (!prev.has(segment.id)) return prev;
            const next = new Set(prev);
            next.delete(segment.id);
            return next;
          });
        },
      );
    },
    [requestTranslation],
  );

  const isPending = useCallback(
    (segment: Segment) =>
      requested.has(segment.id) &&
      segment.translations.length === 0 &&
      segment.translationError === null,
    [requested],
  );

  return { request, isPending };
}
