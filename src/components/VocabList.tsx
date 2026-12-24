/**
 * Saved vocabulary list with multi-select Anki export and incremental loading.
 *
 * Uses `GridList` so per-row delete buttons coexist with multi-row selection.
 */
import { useEffect, useState } from "react";
import {
  Button,
  GridList,
  GridListItem,
  type Selection,
} from "react-aria-components";

import type { VocabItem } from "../lib/types";
import { pruneVocabSelection, resolveSelectedVocabIds } from "../lib/vocab";

type Props = {
  items: VocabItem[];
  totalCount?: number;
  hasMore?: boolean;
  loadingMore?: boolean;
  onLoadMore?: () => void;
  onExport: (ids: string[]) => void;
  onRemove: (id: string) => void;
  exporting?: boolean;
  message?: string | null;
};

export function VocabList({
  items,
  totalCount,
  hasMore,
  loadingMore,
  onLoadMore,
  onExport,
  onRemove,
  exporting,
  message,
}: Props) {
  const [selected, setSelected] = useState<Selection>(new Set());

  useEffect(() => {
    setSelected((prev) => pruneVocabSelection(items, prev));
  }, [items]);

  const selectedIds = resolveSelectedVocabIds(items, selected);
  const effectiveTotal =
    totalCount !== undefined
      ? Math.max(totalCount, items.length)
      : items.length;
  const remaining = Math.max(0, effectiveTotal - items.length);

  return (
    <div className="flex flex-col gap-3">
      <div className="flex items-center gap-3">
        <Button
          isDisabled={selectedIds.length === 0 || exporting}
          className="rounded bg-accent/20 px-3 py-1.5 text-sm outline-none data-[disabled]:opacity-40 data-[focus-visible]:ring-2 data-[focus-visible]:ring-accent data-[hovered]:bg-accent/30"
          onPress={() => onExport(selectedIds)}
        >
          Export to Anki{selectedIds.length > 0 && ` (${selectedIds.length})`}
        </Button>
        <span className="text-xs text-ink-muted">
          {effectiveTotal > items.length
            ? `${items.length} of ${effectiveTotal} words`
            : `${items.length} ${items.length === 1 ? "word" : "words"}`}
        </span>
        <span role="status" className="text-xs text-amber-200">
          {message}
        </span>
      </div>

      <GridList
        aria-label="Saved vocabulary"
        items={items}
        selectionMode="multiple"
        selectedKeys={selected}
        onSelectionChange={setSelected}
        className="flex flex-col gap-2 outline-none"
        renderEmptyState={() => (
          <div className="py-8 text-center text-sm text-ink-muted">
            No saved words yet. Click a word in the subtitles to save it.
          </div>
        )}
      >
        {(item) => (
          <GridListItem
            key={item.id}
            id={item.id}
            textValue={item.lemma}
            className="rounded-lg bg-surface-raised/50 p-3 outline-none ring-1 ring-white/5 data-[focus-visible]:ring-2 data-[focus-visible]:ring-accent data-[hovered]:bg-surface-raised data-[selected]:bg-accent/15"
          >
            <div className="flex items-start gap-3">
              <div className="min-w-0 flex-1">
                <div className="flex items-baseline gap-2">
                  <span className="font-medium">{item.lemma}</span>
                  {item.surface.toLowerCase() !== item.lemma && (
                    <span className="text-xs text-ink-muted">
                      ({item.surface})
                    </span>
                  )}
                  {item.hasAudio && (
                    <span className="rounded bg-white/10 px-1 text-[10px] text-ink-muted">
                      Audio
                    </span>
                  )}
                  {item.ankiNoteId && (
                    <span className="rounded bg-emerald-500/20 px-1 text-[10px] text-emerald-300">
                      In Anki
                    </span>
                  )}
                </div>
                {item.definition && (
                  <p className="mt-1 text-sm text-ink-muted">
                    {item.definition}
                  </p>
                )}
                <p className="mt-1 text-xs opacity-60">{item.sentence}</p>
              </div>
              <Button
                className="shrink-0 rounded bg-white/10 px-2 py-1 text-xs outline-none data-[focus-visible]:ring-2 data-[focus-visible]:ring-accent data-[hovered]:bg-white/20"
                onPress={() => {
                  setSelected((prev) =>
                    pruneVocabSelection(items, prev, item.id),
                  );
                  onRemove(item.id);
                }}
              >
                Delete
              </Button>
            </div>
          </GridListItem>
        )}
      </GridList>

      {hasMore && onLoadMore && (
        <div className="flex justify-center pt-1">
          <Button
            isDisabled={loadingMore}
            className="rounded bg-white/10 px-4 py-1.5 text-sm outline-none data-[disabled]:opacity-50 data-[focus-visible]:ring-2 data-[focus-visible]:ring-accent data-[hovered]:bg-white/20"
            onPress={onLoadMore}
          >
            {loadingMore
              ? "Loading…"
              : remaining > 0
                ? `Load more (${remaining} remaining)`
                : "Load more"}
          </Button>
        </div>
      )}
    </div>
  );
}
