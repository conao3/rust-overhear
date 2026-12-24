import assert from "node:assert/strict";
import { test } from "node:test";

import { audioUrl, formatDuration, formatMs } from "../src/lib/config.ts";

test("formatMs formats minutes and zero-padded seconds", () => {
  assert.equal(formatMs(0), "0:00");
  assert.equal(formatMs(5_400), "0:05");
  assert.equal(formatMs(65_000), "1:05");
});

test("formatDuration formats minutes and seconds without negative values", () => {
  assert.equal(formatDuration(-1000), "0 sec");
  assert.equal(formatDuration(0), "0 sec");
  assert.equal(formatDuration(12_000), "12 sec");
  assert.equal(formatDuration(60_000), "1 min");
  assert.equal(formatDuration(75_000), "1 min 15 sec");
});

test("audioUrl resolves relative paths against graphql endpoint origin", () => {
  assert.equal(audioUrl("/audio/42.wav"), "http://127.0.0.1:4747/audio/42.wav");
});
