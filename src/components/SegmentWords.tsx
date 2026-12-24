import { memo, useEffect, useId, useRef, useState } from "react";

import { useRuby } from "../lib/ruby";
import { displayText, displayWords } from "../lib/casing";
import type { Segment, Token } from "../lib/types";
import { WordPopover } from "./WordPopover";

type Props = {
  segment: Segment;
  onSaveWord?: (segment: Segment, token: Token) => Promise<void>;
  savingWord?: boolean;
  onPinChange?: (pinned: Segment | null) => void;
};

export const SegmentWords = memo(function SegmentWords({
  segment,
  onSaveWord,
  savingWord,
  onPinChange,
}: Props) {
  const { settings } = useRuby();
  const [selected, setSelected] = useState<{
    segment: Segment;
    token: Token;
    label: string;
  } | null>(null);
  const triggerRef = useRef<Element | null>(null);
  const wordsRef = useRef<HTMLSpanElement | null>(null);
  const onPinChangeRef = useRef(onPinChange);
  onPinChangeRef.current = onPinChange;
  const isPinnedRef = useRef(false);
  const dialogId = useId();

  useEffect(() => {
    return () => {
      if (isPinnedRef.current) {
        isPinnedRef.current = false;
        onPinChangeRef.current?.(null);
      }
    };
  }, []);

  const displayed =
    selected &&
    selected.segment.id === segment.id &&
    selected.segment.sourceText === segment.sourceText
      ? segment
      : (selected?.segment ?? segment);
  const words = displayWords(displayed);

  const closePopover = () => {
    isPinnedRef.current = false;
    setSelected(null);
    onPinChange?.(null);
  };

  if (displayed.tokens.length === 0) return displayText(displayed);

  return (
    <>
      <span
        ref={wordsRef}
        className="segment-words"
        data-ruby-enabled={settings?.enabled ?? true}
      >
        {displayed.tokens.map((token, i) => {
          const ruby =
            settings?.enabled &&
            token.ruby &&
            token.ruby.rank > settings.knownWords
              ? token.ruby
              : null;
          const isSelected = selected?.token.index === token.index;
          return (
            <button
              key={token.index}
              type="button"
              data-ruby-level={
                ruby
                  ? ruby.text === null
                    ? "missing"
                    : ruby.rank <= 3000
                      ? "common"
                      : ruby.rank <= 5000
                        ? "intermediate"
                        : "advanced"
                  : undefined
              }
              className="rounded px-0.5 outline-none transition-colors focus-visible:ring-2 focus-visible:ring-accent hover:bg-accent/25 active:bg-accent/40"
              aria-label={`Look up ${words[i]}`}
              aria-haspopup="dialog"
              aria-expanded={isSelected}
              aria-controls={isSelected ? dialogId : undefined}
              onClick={(event) => {
                if (isSelected) {
                  closePopover();
                  return;
                }
                triggerRef.current = event.currentTarget;
                isPinnedRef.current = true;
                setSelected({ segment: displayed, token, label: words[i] });
                onPinChange?.(displayed);
              }}
            >
              {(settings?.enabled ?? true) ? (
                <ruby>
                  <span className="word-surface">{words[i]}</span>
                  {/* biome-ignore lint/a11y/noAriaHiddenOnFocusable: rt is not focusable */}
                  <rt aria-hidden="true" title={ruby?.text ?? undefined}>
                    {ruby?.text}
                  </rt>
                </ruby>
              ) : (
                words[i]
              )}
            </button>
          );
        })}
      </span>
      {selected && (
        <WordPopover
          token={selected.token}
          label={selected.label}
          segment={displayed}
          triggerRef={triggerRef}
          wordsRef={wordsRef}
          dialogId={dialogId}
          onClose={closePopover}
          onSave={onSaveWord}
          saving={savingWord}
        />
      )}
    </>
  );
});
