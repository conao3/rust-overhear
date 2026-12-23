export type SegmentStatus = "INTERIM" | "FINAL";

export type Token = {
  index: number;
  surface: string;
  startMs: number;
  sentenceEnd: boolean;
  ruby: { text: string | null; rank: number } | null;
};

export type Translation = {
  engineId: string;
  text: string;
  targetLang: string;
  fallbackFrom: string | null;
};

export type Segment = {
  id: string;
  startMs: number;
  endMs: number;
  status: SegmentStatus;
  sourceText: string;
  asrEngine: string;
  audioUrl: string;
  tokens: Token[];
  translations: Translation[];
  /** Error reason from the most recent failed translation attempt; cleared once translated. */
  translationError: string | null;
};

export type TranslationEngineInfo = {
  id: string;
  displayName: string;
  available: boolean;
  unavailableReason: string | null;
  sendsDataExternally: boolean;
  isDefault: boolean;
};

export type CaptureState = {
  running: boolean;
  sampleRate: number;
  ringSeconds: number;
  capturedMs: number;
  bufferedMs: number;
  asrEngine: string;
  targetLang: string;
  muted: boolean;
  refiner: string | null;
  captureTarget: string | null;
  translationBacklog: number;
};

export type AudioDevice = {
  id: string;
  description: string;
  kind: "SINK" | "SOURCE";
  isDefault: boolean;
};

export type DictSense = {
  definition: string;
  synonyms: string[];
  examples: string[];
};

export type DictEntry = {
  lemma: string;
  /** Localized part-of-speech label, if provided by the dictionary. */
  posLabel: string | null;
  ipaUs: string | null;
  source: string;
  senses: DictSense[];
};

export type VocabItem = {
  id: string;
  lemma: string;
  surface: string;
  sentence: string;
  translation: string | null;
  definition: string | null;
  hasAudio: boolean;
  createdAt: string;
  ankiNoteId: string | null;
};

export type AnkiExportResult = {
  exported: string[];
  failures: { vocabId: string; reason: string }[];
};

export type Preferences = {
  refinementEnabled: boolean;
  refinementAvailable: boolean;
  refinementReady: boolean;
  refinementError: string | null;
  targetLang: string;
  ollamaModel: string;
  /** Locally pulled Ollama model tags (empty when Ollama is unreachable). */
  ollamaModels: string[];
  apiKeys: { engineId: string; configured: boolean }[];
};

export type RubySettings = {
  enabled: boolean;
  knownWords: number;
  size: number;
};
