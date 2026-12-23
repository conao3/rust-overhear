import assert from "node:assert/strict";
import { test } from "node:test";

import { caseWords, displayText, isAllCaps } from "../src/lib/casing.ts";

test("isAllCaps detects uppercase-only text", () => {
  assert.equal(isAllCaps("HELLO WORLD."), true);
  assert.equal(isAllCaps("Hello WORLD."), false);
  assert.equal(isAllCaps("12345"), false);
});

test("caseWords capitalizes sentence starts and pronoun I", () => {
  const words = [
    { surface: "I'M", sentenceEnd: false },
    { surface: "GOING", sentenceEnd: false },
    { surface: "HOME.", sentenceEnd: true },
    { surface: "I", sentenceEnd: false },
    { surface: "SAID", sentenceEnd: false },
    { surface: "YES!", sentenceEnd: false },
    { surface: "THEN", sentenceEnd: false },
  ];
  assert.deepEqual(caseWords(words), [
    "I'm",
    "going",
    "home.",
    "I",
    "said",
    "yes!",
    "Then",
  ]);
});

test("caseWords treats Unicode closing quotes as sentence endings", () => {
  const words = [
    { surface: "STOP.\u201d", sentenceEnd: false },
    { surface: "WAIT", sentenceEnd: false },
    { surface: "OK?\u2019", sentenceEnd: false },
    { surface: "YES", sentenceEnd: false },
  ];
  assert.deepEqual(caseWords(words), [
    "Stop.\u201d",
    "Wait",
    "ok?\u2019",
    "Yes",
  ]);
});

test("displayText leaves mixed-case text untouched", () => {
  assert.equal(
    displayText({ sourceText: "Hello World.", tokens: [] }),
    "Hello World.",
  );
  assert.equal(
    displayText({ sourceText: "HELLO WORLD.", tokens: [] }),
    "Hello world.",
  );
});
