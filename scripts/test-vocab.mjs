import assert from "node:assert/strict";
import { test } from "node:test";

import {
  VOCAB_PAGE_SIZE,
  hasMoreVocab,
  mergeVocabPages,
  nextVocabOffset,
  pruneVocabSelection,
  resolveSelectedVocabIds,
} from "../src/lib/vocab.ts";

test("mergeVocabPages preserves page order and deduplicates across 200+ items", () => {
  const page1 = Array.from({ length: VOCAB_PAGE_SIZE }, (_, i) => ({
    id: String(450 - i),
  }));
  const page2 = Array.from({ length: VOCAB_PAGE_SIZE }, (_, i) => ({
    id: String(250 - i),
  }));
  // Overlap item "251" intentionally to simulate concurrent save shifting offset by 1.
  const page3 = [
    { id: "251" },
    ...Array.from({ length: 50 }, (_, i) => ({ id: String(50 - i) })),
  ];

  assert.equal(hasMoreVocab(page1.length, 450), true);
  assert.equal(nextVocabOffset(page1.length), 200);

  const twoPages = mergeVocabPages([page1, page2]);
  assert.equal(twoPages.length, 400);
  assert.equal(hasMoreVocab(twoPages.length, 450), true);
  assert.equal(nextVocabOffset(twoPages.length), 400);

  const allPages = mergeVocabPages([page1, page2, page3]);
  assert.equal(allPages.length, 450);
  assert.equal(allPages[0].id, "450");
  assert.equal(allPages[449].id, "1");
  assert.equal(hasMoreVocab(allPages.length, 450), false);
});

test("pruneVocabSelection drops deleted and stale keys including select-all removals", () => {
  const items = [{ id: "10" }, { id: "9" }, { id: "8" }];

  const selected = new Set(["10", "8", "999"]);
  const pruned = pruneVocabSelection(items, selected);
  assert.deepEqual(resolveSelectedVocabIds(items, pruned), ["10", "8"]);

  const afterRemove = pruneVocabSelection(items, pruned, "10");
  assert.deepEqual(resolveSelectedVocabIds(items, afterRemove), ["8"]);

  assert.deepEqual(resolveSelectedVocabIds(items, "all"), ["10", "9", "8"]);
  const afterRemoveFromAll = pruneVocabSelection(items, "all", "9");
  assert.notEqual(afterRemoveFromAll, "all");
  assert.deepEqual(resolveSelectedVocabIds(items, afterRemoveFromAll), [
    "10",
    "8",
  ]);
});
