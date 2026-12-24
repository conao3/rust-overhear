/**
 * Per-segment translate button and pending/error status indicator.
 *
 * Renders nothing when the default translation engine is `none`.
 */
import { Button } from "react-aria-components";

import type { Segment } from "../lib/types";

type Props = {
  segment: Segment;
  translating: boolean;
  canTranslate: boolean;
  onTranslate: (segment: Segment) => void;
  className?: string;
};

export function TranslateAction({
  segment,
  translating,
  canTranslate,
  onTranslate,
  className,
}: Props) {
  if (!canTranslate || segment.status !== "FINAL") return null;
  if (translating) {
    return (
      <p className={`text-sm text-ink-muted/60 ${className ?? ""}`}>
        Translating…
      </p>
    );
  }
  return (
    <div className={`flex items-center gap-2 ${className ?? ""}`}>
      <Button
        className="rounded bg-white/10 px-2 py-1 text-sm text-ink-muted outline-none data-[focus-visible]:ring-2 data-[focus-visible]:ring-accent data-[hovered]:bg-white/20"
        onPress={() => onTranslate(segment)}
      >
        Translate
      </Button>
      {segment.translationError && (
        <span className="text-xs text-amber-300">
          Could not translate ({segment.translationError})
        </span>
      )}
    </div>
  );
}
