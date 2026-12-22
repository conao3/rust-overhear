import { gql } from "@apollo/client";

export const SEGMENT_FIELDS = gql`
  fragment SegmentFields on Segment {
    id
    startMs
    endMs
    status
    sourceText
    asrEngine
    audioUrl
    tokens {
      index
      surface
      startMs
      sentenceEnd
      ruby {
        text
        rank
      }
    }
    translations {
      engineId
      text
      targetLang
      fallbackFrom
    }
    translationError
  }
`;

export const SEGMENTS = gql`
  ${SEGMENT_FIELDS}
  query Segments($limit: Int) {
    segments(limit: $limit) {
      ...SegmentFields
    }
  }
`;

/** Streams both newly discovered segments and in-place revisions for existing IDs. */
export const SEGMENT_UPDATES = gql`
  ${SEGMENT_FIELDS}
  subscription SegmentUpdates {
    segmentUpdates {
      ...SegmentFields
    }
  }
`;

export const CAPTURE_STATE = gql`
  query CaptureState {
    captureState {
      running
      sampleRate
      ringSeconds
      capturedMs
      bufferedMs
      asrEngine
      targetLang
      muted
      refiner
      captureTarget
      translationBacklog
    }
  }
`;

export const TRANSLATION_ENGINES = gql`
  query TranslationEngines {
    translationEngines {
      id
      displayName
      available
      unavailableReason
      sendsDataExternally
      isDefault
    }
  }
`;

/** Switch the default automatic translation engine and persist it across restarts. */
export const SET_DEFAULT_TRANSLATOR = gql`
  mutation SetDefaultTranslator($engineId: ID!) {
    setDefaultTranslator(engineId: $engineId) {
      id
      isDefault
    }
  }
`;

/** Enqueue a segment for translation; the resulting text arrives on `segmentUpdates`. */
export const REQUEST_TRANSLATION = gql`
  mutation RequestTranslation($segmentId: ID!) {
    requestTranslation(segmentId: $segmentId)
  }
`;

export const RETRANSLATE = gql`
  ${SEGMENT_FIELDS}
  mutation Retranslate($segmentId: ID!, $engineId: ID) {
    retranslate(segmentId: $segmentId, engineId: $engineId) {
      ...SegmentFields
    }
  }
`;

/** Mute audio capture during clip replay so monitor playback is not re-transcribed. */
export const MUTE_CAPTURE = gql`
  mutation MuteCapture($ms: Int!) {
    muteCapture(ms: $ms) {
      muted
    }
  }
`;

export const LOOKUP = gql`
  query Lookup($word: String!) {
    lookup(word: $word) {
      lemma
      posLabel
      ipaUs
      source
      senses {
        definition
        synonyms
        examples
      }
    }
  }
`;

export const VOCAB_FIELDS = gql`
  fragment VocabFields on VocabItem {
    id
    lemma
    surface
    sentence
    translation
    definition
    hasAudio
    createdAt
    ankiNoteId
  }
`;

export const VOCAB = gql`
  ${VOCAB_FIELDS}
  query Vocab($limit: Int, $offset: Int) {
    vocab(limit: $limit, offset: $offset) {
      ...VocabFields
    }
    vocabCount
  }
`;

export const SAVE_VOCAB = gql`
  ${VOCAB_FIELDS}
  mutation SaveVocab(
    $segmentId: ID!
    $tokenIndex: Int!
    $sourceText: String!
    $surface: String!
  ) {
    saveVocab(
      segmentId: $segmentId
      tokenIndex: $tokenIndex
      sourceText: $sourceText
      surface: $surface
    ) {
      ...VocabFields
    }
  }
`;

export const REMOVE_VOCAB = gql`
  mutation RemoveVocab($id: ID!) {
    removeVocab(id: $id)
  }
`;

export const EXPORT_TO_ANKI = gql`
  mutation ExportToAnki($vocabIds: [ID!]!, $deck: String) {
    exportToAnki(vocabIds: $vocabIds, deck: $deck) {
      exported
      failures {
        vocabId
        reason
      }
    }
  }
`;

export const AUDIO_DEVICES = gql`
  query AudioDevices {
    audioDevices {
      id
      description
      kind
      isDefault
    }
  }
`;

/** Switch the PipeWire capture node (`deviceId: null` restores the default sink monitor). */
export const SET_CAPTURE_DEVICE = gql`
  mutation SetCaptureDevice($deviceId: ID) {
    setCaptureDevice(deviceId: $deviceId) {
      captureTarget
    }
  }
`;

const PREFERENCE_FIELDS = `
  refinementEnabled
  refinementAvailable
  refinementReady
  refinementError
  targetLang
  ollamaModel
  ollamaModels
  apiKeys {
    engineId
    configured
  }
`;

export const PREFERENCES = gql`
  query Preferences {
    preferences {
      ${PREFERENCE_FIELDS}
    }
  }
`;

export const SET_TARGET_LANG = gql`
  mutation SetTargetLang($lang: String!) {
    setTargetLang(lang: $lang) {
      ${PREFERENCE_FIELDS}
    }
  }
`;

export const SET_OLLAMA_MODEL = gql`
  mutation SetOllamaModel($model: String!) {
    setOllamaModel(model: $model) {
      ${PREFERENCE_FIELDS}
    }
  }
`;

/** Omit `key` to delete a stored API key; raw secrets are never returned by the server. */
export const SET_API_KEY = gql`
  mutation SetApiKey($engineId: ID!, $key: String) {
    setApiKey(engineId: $engineId, key: $key) {
      ${PREFERENCE_FIELDS}
    }
  }
`;

export const SET_REFINEMENT_ENABLED = gql`
  mutation SetRefinementEnabled($enabled: Boolean!) {
    setRefinementEnabled(enabled: $enabled) {
      ${PREFERENCE_FIELDS}
    }
  }
`;

export const RUBY_SETTINGS_UPDATES = gql`
  subscription RubySettingsUpdates {
    rubySettingsUpdates {
      enabled
      knownWords
      size
    }
  }
`;

export const SET_RUBY_SETTINGS = gql`
  mutation SetRubySettings($enabled: Boolean!, $knownWords: Int!, $size: Int!) {
    setRubySettings(enabled: $enabled, knownWords: $knownWords, size: $size) {
      enabled
      knownWords
      size
    }
  }
`;
