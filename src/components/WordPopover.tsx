/**
 * Dictionary lookup popover for a clicked subtitle word.
 *
 * Queries dictionary entries lazily only for the active word, and switches to a
 * full-window modal dialog in compact caption overlay windows (`<= 320px` tall).
 */
import { useQuery } from "@apollo/client/react";
import {
  useEffect,
  useState,
  useSyncExternalStore,
  type RefObject,
} from "react";
import {
  Button,
  Dialog,
  Heading,
  Modal,
  ModalOverlay,
  Popover,
} from "react-aria-components";

import { LOOKUP } from "../lib/queries";
import { displayText } from "../lib/casing";
import type { DictEntry, Segment, Token } from "../lib/types";

type Props = {
  token: Token;
  /** Cased word surface shown in the heading; dictionary lookup still uses `token.surface`. */
  label: string;
  segment: Segment;
  triggerRef: RefObject<Element | null>;
  wordsRef?: RefObject<HTMLElement | null>;
  dialogId: string;
  onClose: () => void;
  onSave?: (segment: Segment, token: Token) => Promise<void>;
  saving?: boolean;
};

export function WordPopover({
  token,
  label,
  segment,
  triggerRef,
  wordsRef,
  dialogId,
  onClose,
  onSave,
  saving,
}: Props) {
  const compact = useSyncExternalStore(subscribeCompact, isCompact);
  const { data, loading, error, refetch } = useQuery<{ lookup: DictEntry[] }>(
    LOOKUP,
    {
      variables: { word: token.surface },
    },
  );
  const [saveMessage, setSaveMessage] = useState<string | null>(null);
  const [saved, setSaved] = useState(false);

  // biome-ignore lint/correctness/useExhaustiveDependencies: a different word must reset the save state
  useEffect(() => {
    setSaveMessage(null);
    setSaved(false);
  }, [segment.id, token.index, token.surface]);

  const entries = data?.lookup ?? [];

  const save = async () => {
    setSaveMessage(null);
    try {
      await onSave?.(segment, token);
      setSaved(true);
      setSaveMessage(`Saved "${label}" to vocabulary`);
    } catch (err) {
      setSaveMessage(err instanceof Error ? err.message : String(err));
    }
  };

  const dialog = (
    <Dialog
      id={dialogId}
      aria-label={`Dictionary: ${label}`}
      className="dictionary-dialog flex min-h-0 flex-col outline-none"
    >
      <div className="flex shrink-0 items-center justify-between gap-3 border-b border-white/10 px-4 py-2">
        <Heading
          slot="title"
          className="min-w-0 break-words text-lg font-semibold"
        >
          {label}
        </Heading>
        <div className="flex shrink-0 items-center gap-2">
          {onSave && (
            <Button
              isDisabled={saving || saved}
              className="rounded bg-accent/20 px-2 py-1 text-xs outline-none data-[disabled]:opacity-50 data-[focus-visible]:ring-2 data-[focus-visible]:ring-accent data-[hovered]:bg-accent/30"
              onPress={() => void save()}
            >
              {saved ? "Saved" : saving ? "Saving…" : "Save word"}
            </Button>
          )}
          <Button
            onPress={onClose}
            aria-label="Close dictionary"
            className="rounded px-2 py-1 text-xs text-ink-muted outline-none data-[focus-visible]:ring-2 data-[focus-visible]:ring-accent data-[hovered]:bg-white/10"
          >
            Close
          </Button>
        </div>
      </div>
      <section
        aria-label="Definitions"
        // biome-ignore lint/a11y/noNoninteractiveTabindex: keyboard users need to scroll this region
        tabIndex={0}
        className="min-h-0 overflow-y-auto overscroll-contain px-4 py-3 text-sm outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-accent"
      >
        {saveMessage && (
          <p role="status" className="mb-3 text-accent">
            {saveMessage}
          </p>
        )}
        {loading ? (
          <p role="status" className="text-ink-muted">
            Looking up…
          </p>
        ) : error ? (
          <div role="alert">
            <p className="text-amber-300">Could not load dictionary entries.</p>
            <Button
              className="mt-2 rounded bg-white/10 px-2 py-1 outline-none data-[focus-visible]:ring-2 data-[focus-visible]:ring-accent"
              onPress={() => void refetch().catch(() => {})}
            >
              Retry
            </Button>
          </div>
        ) : entries.length === 0 ? (
          <p className="text-ink-muted">
            No dictionary entry for &quot;{label}&quot;.
          </p>
        ) : (
          <div className="flex flex-col gap-4">
            {entries.map((entry, index) => (
              // biome-ignore lint/suspicious/noArrayIndexKey: entries are fixed for a word and can repeat
              <section key={`${entry.source}-${entry.lemma}-${index}`}>
                <h3 className="flex flex-wrap items-baseline gap-2">
                  <span className="font-medium">{entry.lemma}</span>
                  {entry.posLabel && (
                    <span className="rounded bg-white/10 px-1 text-xs text-ink-muted">
                      {entry.posLabel}
                    </span>
                  )}
                  <span className="text-xs text-ink-muted">
                    {entry.source === "ejdict"
                      ? "English-Japanese (EJDict)"
                      : entry.source === "wordnet-ja"
                        ? "English-Japanese (Japanese WordNet)"
                        : entry.source === "wordnet"
                          ? "English (WordNet)"
                          : entry.source}
                  </span>
                </h3>
                {entry.ipaUs && (
                  <p className="mt-1 break-words">
                    <span className="mr-2 text-xs text-ink-muted">US IPA</span>
                    <span lang="en-US">{entry.ipaUs}</span>
                  </p>
                )}
                <ol className="mt-1 list-decimal space-y-2 pl-5 text-ink-muted">
                  {entry.senses.map((sense, i) => (
                    // biome-ignore lint/suspicious/noArrayIndexKey: senses are fixed and can repeat
                    <li key={i}>
                      {sense.definition}
                      {sense.synonyms.length > 0 && (
                        <span className="ml-1 opacity-70">
                          = {sense.synonyms.join(", ")}
                        </span>
                      )}
                      {sense.examples.map((example, j) => (
                        // biome-ignore lint/suspicious/noArrayIndexKey: examples are fixed and can repeat
                        <p key={j} className="mt-1 text-xs italic">
                          {example}
                        </p>
                      ))}
                    </li>
                  ))}
                </ol>
              </section>
            ))}
          </div>
        )}
        {!compact && (
          <p className="mt-4 border-t border-white/10 pt-3 text-xs text-ink-muted">
            {displayText(segment)}
          </p>
        )}
      </section>
    </Dialog>
  );

  return compact ? (
    <ModalOverlay
      isOpen
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
      isDismissable
      className="fixed inset-0 z-50 flex bg-surface-raised"
    >
      <Modal className="flex h-full w-full min-w-0 flex-col">{dialog}</Modal>
    </ModalOverlay>
  ) : (
    <Popover
      isOpen
      triggerRef={triggerRef}
      shouldCloseOnInteractOutside={(element) =>
        !wordsRef?.current?.contains(element)
      }
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
      placement="bottom"
      containerPadding={8}
      maxHeight={480}
      className="dictionary-popover z-50 flex w-96 max-w-[calc(100vw-16px)] flex-col overflow-hidden rounded-lg border border-white/10 bg-surface-raised shadow-xl"
    >
      {dialog}
    </Popover>
  );
}

const compactQuery = window.matchMedia("(max-height: 320px)");

function isCompact() {
  return compactQuery.matches;
}

function subscribeCompact(onChange: () => void) {
  compactQuery.addEventListener("change", onChange);
  return () => compactQuery.removeEventListener("change", onChange);
}
