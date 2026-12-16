import assert from "node:assert/strict";
import { test } from "node:test";

import { filterHistory, insertRecentSegment } from "../src/lib/history.ts";

const rows = [
  { id: "2", sourceText: "New YORK", translations: [{ text: "ニューヨーク" }] },
  { id: "1", sourceText: "Yorkshire", translations: [] },
];

test("matches source and translated text across terms, case, and width", () => {
  assert.deepEqual(filterHistory(rows, " ＹＯＲＫ  ニューヨーク "), [rows[0]]);
  assert.deepEqual(filterHistory(rows, "york"), rows);
  assert.deepEqual(filterHistory(rows, "york berlin"), []);
});

test("an empty search leaves the original ordered collection unchanged", () => {
  assert.equal(filterHistory(rows, "  "), rows);
  assert.deepEqual(filterHistory([], "york"), []);
});

test("a delayed update cannot move an older subtitle into the latest caption", () => {
  const recent = [{ id: "9" }, { id: "11" }];
  assert.equal(insertRecentSegment(recent, { id: "8" }, 2), recent);
  assert.equal(insertRecentSegment(recent, { id: "9" }, 2), recent);
  assert.deepEqual(insertRecentSegment(recent, { id: "10" }, 2), [
    { id: "10" },
    { id: "11" },
  ]);
  assert.deepEqual(insertRecentSegment(recent, { id: "12" }, 2), [
    { id: "11" },
    { id: "12" },
  ]);
});
