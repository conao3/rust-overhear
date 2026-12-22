/**
 * Pagination and multi-selection helpers for the saved vocabulary list.
 */

export const VOCAB_PAGE_SIZE = 200;

export type SelectionKey = string | number;
export type SelectionModel = "all" | ReadonlySet<SelectionKey>;

/**
 * Flatten loaded vocabulary pages in order while removing duplicate item IDs
 * that can appear if new items are saved or deleted between page loads.
 */
export function mergeVocabPages<T extends { id: string }>(
  pages: readonly (readonly T[])[],
): T[] {
  const seen = new Set<string>();
  const merged: T[] = [];
  for (const page of pages) {
    for (const item of page) {
      if (!seen.has(item.id)) {
        seen.add(item.id);
        merged.push(item);
      }
    }
  }
  return merged;
}

export function hasMoreVocab(loadedCount: number, totalCount: number): boolean {
  return loadedCount < totalCount;
}

export function nextVocabOffset(loadedCount: number): number {
  return Math.max(0, loadedCount);
}

/**
 * Resolve currently selected vocabulary IDs in display order, restricted to
 * items currently loaded in the list.
 */
export function resolveSelectedVocabIds<T extends { id: string }>(
  items: readonly T[],
  selected: SelectionModel,
): string[] {
  if (selected === "all") {
    return items.map((item) => item.id);
  }
  return items.filter((item) => selected.has(item.id)).map((item) => item.id);
}

/**
 * Remove deleted or stale IDs from a `GridList` selection state.
 *
 * When `removedId` is removed while `selected === "all"`, converts `"all"` to
 * an explicit set of the remaining loaded items so subsequently loaded pages
 * or newly saved items are not implicitly marked as selected.
 */
export function pruneVocabSelection<T extends { id: string }>(
  items: readonly T[],
  selected: SelectionModel,
  removedId?: string,
): "all" | Set<SelectionKey> {
  if (selected === "all") {
    if (removedId === undefined) {
      return "all";
    }
    return new Set(
      items.filter((item) => item.id !== removedId).map((item) => item.id),
    );
  }

  const validIds = new Set<SelectionKey>(items.map((item) => item.id));
  const next = new Set<SelectionKey>();
  for (const key of selected) {
    if (validIds.has(key) && key !== removedId) {
      next.add(key);
    }
  }
  return next;
}
