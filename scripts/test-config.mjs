import assert from "node:assert/strict";
import { test } from "node:test";

import { audioUrl, formatDuration, formatMs } from "../src/lib/config.ts";

test("formatMs formats minutes and zero-padded seconds", () => {
  assert.equal(formatMs(0), "0:00");
  assert.equal(formatMs(5_400), "0:05");
  assert.equal(formatMs(65_000), "1:05");
});

test("formatDuration formats minutes and seconds without negative values", () => {
  assert.equal(formatDuration(-1000), "0秒");
  assert.equal(formatDuration(0), "0秒");
  assert.equal(formatDuration(12_000), "12秒");
  assert.equal(formatDuration(60_000), "1分");
  assert.equal(formatDuration(75_000), "1分15秒");
});

test("audioUrl resolves relative paths against graphql endpoint origin", () => {
  assert.equal(audioUrl("/audio/42.wav"), "http://127.0.0.1:4747/audio/42.wav");
});
