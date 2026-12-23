/**
 * Display-only sentence casing normalizer for all-caps `april-asr` output.
 *
 * The English `april-asr` model emits uppercase text. For lines not yet replaced by
 * `whisper.cpp`, lowercase words and capitalize sentence starts plus standalone `I`
 * (matching Live Captions `token_capitalizer`). Dictionary lookups still use raw tokens.
 */
import type { Segment } from "./types";

/** Return true when `text` contains ASCII letters and zero lowercase letters. */
export function isAllCaps(text: string): boolean {
  return /[A-Z]/.test(text) && !/[a-z]/.test(text);
}

const SENTENCE_END = /[.!?]["')\u201d\u2019\]]*$/;

/** Capitalize the first ASCII letter in `word`. */
function capitalize(word: string): string {
  const i = word.search(/[A-Za-z]/);
  return i < 0
    ? word
    : word.slice(0, i) + word[i].toUpperCase() + word.slice(i + 1);
}

/** Normalize casing across `words`; `sentenceEnd` marks sentence-ending tokens. */
export function caseWords(
  words: { surface: string; sentenceEnd: boolean }[],
): string[] {
  let atSentenceStart = true;
  return words.map(({ surface, sentenceEnd }) => {
    let word = surface.toLowerCase();
    // I / I'M / I'LL / I'D / I'VE
    word = word.replace(/^i(?=$|')/, "I");
    if (atSentenceStart) word = capitalize(word);
    atSentenceStart = sentenceEnd || SENTENCE_END.test(surface);
    return word;
  });
}

/** Format per-token display words for `segment`, leaving mixed-case text untouched. */
export function displayWords(segment: Segment): string[] {
  if (!isAllCaps(segment.sourceText)) {
    return segment.tokens.map((t) => t.surface);
  }
  return caseWords(segment.tokens);
}

/** Format full display text for `segment`, falling back to whitespace-split `sourceText`. */
export function displayText(segment: Segment): string {
  if (!isAllCaps(segment.sourceText)) return segment.sourceText;
  const words =
    segment.tokens.length > 0
      ? segment.tokens
      : segment.sourceText
          .split(/\s+/)
          .filter(Boolean)
          .map((surface) => ({ surface, sentenceEnd: false }));
  return caseWords(words).join(" ");
}
