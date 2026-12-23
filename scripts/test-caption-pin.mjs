import assert from "node:assert/strict";
import { test } from "node:test";

import {
  selectCaptionWindowView,
  selectStudioView,
  syncPinnedSegment,
} from "../src/lib/captionPin.ts";

function seg(id, sourceText, overrides = {}) {
  return {
    id: String(id),
    startMs: Number(id) * 1000,
    endMs: Number(id) * 1000 + 800,
    status: "FINAL",
    sourceText,
    asrEngine: "april",
    audioUrl: `/audio/${id}.wav`,
    tokens: [],
    translations: [],
    translationError: null,
    ...overrides,
  };
}

test("selectStudioView pins caption snapshot and prevents duplicate row in history", () => {
  const s9 = seg("9", "PREVIOUS LINE");
  const s10 = seg("10", "PINNED LINE");
  const s11 = seg("11", "NEW INCOMING LINE", {
    status: "INTERIM",
    translations: [
      {
        engineId: "ollama",
        text: "新しい訳",
        targetLang: "ja",
        fallbackFrom: null,
      },
    ],
  });

  const unpinned = selectStudioView([s9, s10], null, null);
  assert.equal(unpinned.caption?.id, "10");
  assert.deepEqual(
    unpinned.history.map((s) => s.id),
    ["9"],
  );

  // While s10 is pinned and s11 arrives, CaptionBar stays on s10 (time, status, text, translation)
  // and s10 is not duplicated into SegmentHistory.
  const pinnedView = selectStudioView([s9, s10, s11], s10, null);
  assert.equal(pinnedView.caption?.id, "10");
  assert.equal(pinnedView.caption?.sourceText, "PINNED LINE");
  assert.equal(pinnedView.caption?.status, "FINAL");
  assert.deepEqual(pinnedView.caption?.translations, []);
  assert.deepEqual(
    pinnedView.history.map((s) => s.id),
    ["9"],
  );

  // Once unpinned, CaptionBar advances to s11 and s10 moves cleanly to the top of history.
  const afterClose = selectStudioView([s9, s10, s11], null, null);
  assert.equal(afterClose.caption?.id, "11");
  assert.deepEqual(
    afterClose.history.map((s) => s.id),
    ["10", "9"],
  );
});

test("syncPinnedSegment accepts translations for identical text but ignores Whisper token replacement", () => {
  const original = seg("10", "HELLO WORLD", { status: "INTERIM" });
  const translatedSameText = seg("10", "HELLO WORLD", {
    status: "FINAL",
    translations: [
      {
        engineId: "ollama",
        text: "こんにちは世界",
        targetLang: "ja",
        fallbackFrom: null,
      },
    ],
  });
  const synced = syncPinnedSegment(original, [translatedSameText]);
  assert.equal(synced.sourceText, "HELLO WORLD");
  assert.equal(synced.status, "FINAL");
  assert.equal(synced.translations[0].text, "こんにちは世界");

  // If Whisper replaces sourceText while a word popover is open, keep the pinned snapshot intact.
  const whisperReplaced = seg("10", "Hello, world.", {
    asrEngine: "april+whisper",
    translations: [],
  });
  const frozen = syncPinnedSegment(original, [whisperReplaced]);
  assert.equal(frozen, original);
});

test("selectStudioView keeps an open history row mounted even after eviction beyond 50 rows", () => {
  const evicted = seg("1", "OLDEST ROW");
  const live = [seg("51", "ROW 51"), seg("52", "ROW 52"), seg("53", "ROW 53")];
  const view = selectStudioView(live, null, evicted);
  assert.equal(view.caption?.id, "53");
  assert.deepEqual(
    view.history.map((s) => s.id),
    ["52", "51", "1"],
  );
});

test("selectCaptionWindowView freezes both lines and translation while popover is open", () => {
  const s9 = seg("9", "FIRST SENTENCE");
  const s10 = seg("10", "SECOND SENTENCE");
  const initial = selectCaptionWindowView([s9, s10], null);
  assert.equal(initial.previous?.id, "9");
  assert.equal(initial.current?.id, "10");

  const s11 = seg("11", "THIRD SENTENCE", {
    translations: [
      {
        engineId: "ollama",
        text: "三番目",
        targetLang: "ja",
        fallbackFrom: null,
      },
    ],
  });
  const whilePinned = selectCaptionWindowView([s10, s11], initial);
  assert.equal(whilePinned.previous?.id, "9");
  assert.equal(whilePinned.current?.id, "10");
  assert.deepEqual(whilePinned.current?.translations, []);

  // Translation arriving for pinned s10 updates s10 without shifting lines to s11.
  const s10Translated = seg("10", "SECOND SENTENCE", {
    translations: [
      {
        engineId: "ollama",
        text: "二番目",
        targetLang: "ja",
        fallbackFrom: null,
      },
    ],
  });
  const updatedPin = selectCaptionWindowView([s10Translated, s11], initial);
  assert.equal(updatedPin.previous?.id, "9");
  assert.equal(updatedPin.current?.id, "10");
  assert.equal(updatedPin.current?.translations[0].text, "二番目");
});
