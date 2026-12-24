import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useMutation, useQuery, useSubscription } from "@apollo/client/react";

import { Tab, TabList, TabPanel, Tabs } from "react-aria-components";

import { CaptionBar } from "./components/CaptionBar";
import { DevicePicker } from "./components/DevicePicker";
import { EnginePicker } from "./components/EnginePicker";
import { SegmentHistory } from "./components/SegmentHistory";
import { SettingsPanel } from "./components/SettingsPanel";
import { VocabList } from "./components/VocabList";
import { selectStudioView } from "./lib/captionPin";
import {
  AudioUnavailableError,
  fetchAudioObjectUrl,
  formatDuration,
} from "./lib/config";
import { filterHistory, insertRecentSegment } from "./lib/history";
import {
  AUDIO_DEVICES,
  CAPTURE_STATE,
  EXPORT_TO_ANKI,
  MUTE_CAPTURE,
  REMOVE_VOCAB,
  RETRANSLATE,
  SAVE_VOCAB,
  SEGMENTS,
  SEGMENT_UPDATES,
  SET_CAPTURE_DEVICE,
  SET_DEFAULT_TRANSLATOR,
  TRANSLATION_ENGINES,
  VOCAB,
} from "./lib/queries";
import { useTranslationRequests } from "./lib/translation";
import type {
  AnkiExportResult,
  AudioDevice,
  CaptureState,
  Segment,
  Token,
  TranslationEngineInfo,
  VocabItem,
} from "./lib/types";
import {
  VOCAB_PAGE_SIZE,
  hasMoreVocab,
  mergeVocabPages,
  nextVocabOffset,
} from "./lib/vocab";

const HISTORY_LIMIT = 50;

export function App() {
  const [playError, setPlayError] = useState<string | null>(null);
  const audioRef = useRef<HTMLAudioElement | null>(null);
  const objectUrlRef = useRef<string | null>(null);
  const playbackRequest = useRef<AbortController | null>(null);
  const [historySearch, setHistorySearch] = useState("");
  const [pinnedCaption, setPinnedCaption] = useState<Segment | null>(null);
  const [pinnedHistory, setPinnedHistory] = useState<{
    rowId: string;
    segment: Segment;
  } | null>(null);

  useEffect(() => {
    const audio = audioRef.current;
    return () => {
      playbackRequest.current?.abort();
      audio?.pause();
      if (objectUrlRef.current) URL.revokeObjectURL(objectUrlRef.current);
    };
  }, []);

  const { data: segmentsData } = useQuery<{ segments: Segment[] }>(SEGMENTS, {
    variables: { limit: HISTORY_LIMIT },
  });
  const { data: engineData } = useQuery<{
    translationEngines: TranslationEngineInfo[];
  }>(TRANSLATION_ENGINES);
  const { data: stateData } = useQuery<{ captureState: CaptureState }>(
    CAPTURE_STATE,
    {
      pollInterval: 5000,
    },
  );
  const [retranslate] = useMutation(RETRANSLATE);
  const translation = useTranslationRequests();
  const [setDefaultTranslator] = useMutation(SET_DEFAULT_TRANSLATOR);
  const [muteCapture] = useMutation(MUTE_CAPTURE);
  const { data: deviceData } = useQuery<{ audioDevices: AudioDevice[] }>(
    AUDIO_DEVICES,
  );
  const [setCaptureDevice] = useMutation(SET_CAPTURE_DEVICE);
  const {
    data: vocabData,
    client: apolloClient,
    refetch: refetchFirstVocabPage,
  } = useQuery<{
    vocab: VocabItem[];
    vocabCount: number;
  }>(VOCAB, { variables: { limit: VOCAB_PAGE_SIZE, offset: 0 } });
  const [extraVocabPages, setExtraVocabPages] = useState<VocabItem[][]>([]);
  const extraPageCountRef = useRef(0);
  extraPageCountRef.current = extraVocabPages.length;
  const [loadingMoreVocab, setLoadingMoreVocab] = useState(false);

  const [saveVocab, { loading: savingWord }] = useMutation(SAVE_VOCAB);
  const [removeVocab] = useMutation(REMOVE_VOCAB);
  const [exportToAnki, { loading: exporting }] = useMutation<{
    exportToAnki: AnkiExportResult;
  }>(EXPORT_TO_ANKI);
  const [vocabMessage, setVocabMessage] = useState<string | null>(null);

  // In-place Interim -> Final revisions are absorbed by normalized Segment cache entries;
  // only newly discovered IDs need to be appended here.
  useSubscription<{ segmentUpdates: Segment }>(SEGMENT_UPDATES, {
    ignoreResults: true,
    onData: ({ data, client }) => {
      const incoming = data.data?.segmentUpdates;
      if (!incoming) return;
      client.cache.updateQuery<{ segments: Segment[] }>(
        { query: SEGMENTS, variables: { limit: HISTORY_LIMIT } },
        (prev) => {
          const list = prev?.segments ?? [];
          const segments = insertRecentSegment(list, incoming, HISTORY_LIMIT);
          return segments === list ? prev : { segments };
        },
      );
    },
  });

  const segments = useMemo(() => segmentsData?.segments ?? [], [segmentsData]);
  const studioView = useMemo(
    () =>
      selectStudioView(segments, pinnedCaption, pinnedHistory?.segment ?? null),
    [segments, pinnedCaption, pinnedHistory],
  );
  const latest = studioView.caption;
  const history = studioView.history;
  const visibleHistory = useMemo(
    () => filterHistory(history, historySearch),
    [history, historySearch],
  );
  const engines = engineData?.translationEngines ?? [];
  const engineId = engines.find((e) => e.isDefault)?.id ?? null;
  const canTranslate = engineId !== null && engineId !== "none";

  const handleHistoryPinChange = useCallback(
    (rowId: string, pinned: Segment | null) => {
      setPinnedHistory((prev) =>
        pinned
          ? { rowId, segment: pinned }
          : prev?.rowId === rowId
            ? null
            : prev,
      );
    },
    [],
  );

  const play = useCallback(
    async (url: string, durationMs: number) => {
      const audio = audioRef.current;
      if (!audio) return;
      playbackRequest.current?.abort();
      const request = new AbortController();
      playbackRequest.current = request;
      audio.pause();
      audio.removeAttribute("src");
      if (objectUrlRef.current) URL.revokeObjectURL(objectUrlRef.current);
      objectUrlRef.current = null;
      setPlayError(null);

      let objectUrl: string | null = null;
      try {
        objectUrl = await fetchAudioObjectUrl(url, request.signal);
        if (request.signal.aborted) return;
        // Mute only after the clip is ready, and do not play if muting fails.
        await muteCapture({ variables: { ms: durationMs + 800 } });
        if (request.signal.aborted) return;
        objectUrlRef.current = objectUrl;
        audio.src = objectUrl;
        objectUrl = null;
        await audio.play();
      } catch (err) {
        if (request.signal.aborted) return;
        setPlayError(
          err instanceof AudioUnavailableError
            ? err.message
            : `Could not play the audio (${err instanceof Error ? err.message : String(err)})`,
        );
      } finally {
        if (objectUrl) URL.revokeObjectURL(objectUrl);
      }
    },
    [muteCapture],
  );

  const captureState = stateData?.captureState;
  const vocab = useMemo(
    () => mergeVocabPages([vocabData?.vocab ?? [], ...extraVocabPages]),
    [vocabData, extraVocabPages],
  );
  const vocabCount = Math.max(vocabData?.vocabCount ?? 0, vocab.length);
  const hasMoreVocabItems = hasMoreVocab(vocab.length, vocabCount);
  const devices = deviceData?.audioDevices ?? [];

  const refreshVocab = useCallback(async () => {
    const extraCount = extraPageCountRef.current;
    await refetchFirstVocabPage({ limit: VOCAB_PAGE_SIZE, offset: 0 });
    if (extraCount === 0) return;
    const pages = await Promise.all(
      Array.from({ length: extraCount }, (_, index) =>
        apolloClient.query<{ vocab: VocabItem[]; vocabCount: number }>({
          query: VOCAB,
          variables: {
            limit: VOCAB_PAGE_SIZE,
            offset: (index + 1) * VOCAB_PAGE_SIZE,
          },
          fetchPolicy: "network-only",
        }),
      ),
    );
    setExtraVocabPages(
      pages
        .map((res) => res.data?.vocab ?? [])
        .filter((page) => page.length > 0),
    );
  }, [apolloClient, refetchFirstVocabPage]);

  const loadMoreVocab = useCallback(async () => {
    if (loadingMoreVocab || !hasMoreVocabItems) return;
    setLoadingMoreVocab(true);
    try {
      const res = await apolloClient.query<{
        vocab: VocabItem[];
        vocabCount: number;
      }>({
        query: VOCAB,
        variables: {
          limit: VOCAB_PAGE_SIZE,
          offset: nextVocabOffset(vocab.length),
        },
        fetchPolicy: "network-only",
      });
      const nextPage = res.data?.vocab ?? [];
      if (nextPage.length > 0) {
        setExtraVocabPages((prev) => [...prev, nextPage]);
      }
    } catch (err) {
      setVocabMessage(
        `Could not load more words (${err instanceof Error ? err.message : String(err)})`,
      );
    } finally {
      setLoadingMoreVocab(false);
    }
  }, [apolloClient, hasMoreVocabItems, loadingMoreVocab, vocab.length]);

  const onPlay = useCallback(
    (segment: Segment) =>
      void play(segment.audioUrl, segment.endMs - segment.startMs),
    [play],
  );

  const retranslatingRef = useRef(new Set<string>());
  const [retranslatingIds, setRetranslatingIds] = useState<ReadonlySet<string>>(
    new Set(),
  );
  const onRetranslate = useCallback(
    (segment: Segment) => {
      if (retranslatingRef.current.has(segment.id)) return;
      retranslatingRef.current.add(segment.id);
      setRetranslatingIds(new Set(retranslatingRef.current));
      void retranslate({
        variables: { segmentId: segment.id, engineId },
      }).finally(() => {
        retranslatingRef.current.delete(segment.id);
        setRetranslatingIds(new Set(retranslatingRef.current));
      });
    },
    [retranslate, engineId],
  );

  const isSegmentTranslating = useCallback(
    (segment: Segment) =>
      translation.isPending(segment) || retranslatingIds.has(segment.id),
    [translation, retranslatingIds],
  );

  const onSaveWord = useCallback(
    async (segment: Segment, token: Token) => {
      setVocabMessage(null);
      try {
        const res = await saveVocab({
          variables: {
            segmentId: segment.id,
            tokenIndex: token.index,
            sourceText: segment.sourceText,
            surface: token.surface,
          },
        });
        await refreshVocab();
        const saved = (res.data as { saveVocab?: VocabItem } | null | undefined)
          ?.saveVocab;
        setVocabMessage(saved ? `Saved "${saved.lemma}" to vocabulary` : null);
      } catch (err) {
        setVocabMessage(
          `Could not save the word (${err instanceof Error ? err.message : String(err)})`,
        );
        throw err;
      }
    },
    [refreshVocab, saveVocab],
  );

  const onExport = useCallback(
    async (ids: string[]) => {
      setVocabMessage(null);
      try {
        const res = await exportToAnki({
          variables: { vocabIds: ids, deck: "overhear" },
        });
        await refreshVocab();
        const result = res.data?.exportToAnki;
        if (!result) return;
        setVocabMessage(
          result.failures.length > 0
            ? `Exported ${result.exported.length}, failed ${result.failures.length}: ${result.failures[0].reason}`
            : `Exported ${result.exported.length} to Anki`,
        );
      } catch (err) {
        setVocabMessage(
          `Could not export to Anki (${err instanceof Error ? err.message : String(err)})`,
        );
      }
    },
    [exportToAnki, refreshVocab],
  );

  return (
    <div className="mx-auto flex h-full max-w-4xl flex-col gap-4 p-6">
      <header className="flex flex-wrap items-center justify-between gap-x-4 gap-y-2">
        <div className="min-w-0">
          <h1 className="text-xl font-semibold">overhear</h1>
          <p className="mt-1 flex flex-wrap items-center gap-x-3 gap-y-1 text-xs text-ink-muted">
            {captureState ? (
              <span className="inline-flex items-center gap-1.5">
                <span
                  aria-hidden="true"
                  className={`h-1.5 w-1.5 rounded-full ${captureState.running ? "bg-accent" : "bg-amber-400"}`}
                />
                {captureState.running
                  ? "Capturing audio"
                  : "Reconnecting to audio…"}
              </span>
            ) : (
              "Connecting…"
            )}
            {captureState && captureState.translationBacklog > 0 && (
              <span>
                Translations queued: {captureState.translationBacklog}
              </span>
            )}
          </p>
        </div>
        <div className="flex flex-wrap items-center gap-x-4 gap-y-2">
          <DevicePicker
            devices={devices}
            selected={captureState?.captureTarget ?? null}
            onChange={(deviceId) => {
              void setCaptureDevice({
                variables: { deviceId },
                refetchQueries: [CAPTURE_STATE],
              });
            }}
          />
          <EnginePicker
            engines={engines}
            selected={engineId}
            onChange={(id) => {
              void setDefaultTranslator({ variables: { engineId: id } });
            }}
          />
        </div>
      </header>

      <CaptionBar
        segment={latest}
        onSaveWord={onSaveWord}
        savingWord={savingWord}
        onTranslate={translation.request}
        translating={latest ? isSegmentTranslating(latest) : false}
        canTranslate={canTranslate}
        onPinChange={setPinnedCaption}
      />

      {playError && (
        <p
          role="alert"
          className="rounded bg-amber-500/15 px-3 py-2 text-sm text-amber-200"
        >
          {playError}
        </p>
      )}

      <Tabs className="flex min-h-0 flex-1 flex-col gap-3">
        <TabList aria-label="Studio views" className="flex gap-1">
          {[
            { id: "history", label: `History (${history.length})` },
            { id: "vocab", label: `Vocabulary (${vocabCount})` },
            { id: "settings", label: "Settings" },
          ].map((tab) => (
            <Tab
              key={tab.id}
              id={tab.id}
              className="cursor-pointer rounded px-3 py-1.5 text-sm outline-none data-[focus-visible]:ring-2 data-[focus-visible]:ring-accent data-[hovered]:bg-white/10 data-[selected]:bg-accent/20"
            >
              {tab.label}
            </Tab>
          ))}
        </TabList>

        <TabPanel
          id="history"
          className="min-h-0 flex-1 overflow-y-auto outline-none"
        >
          {captureState && (
            <p className="mb-3 text-xs leading-relaxed text-ink-muted">
              Use Replay on a row to hear it again. Audio is kept for up to{" "}
              {formatDuration(captureState.ringSeconds * 1000)}, and the oldest
              audio is deleted first.
            </p>
          )}
          <div className="mb-3 flex flex-wrap items-center gap-2">
            <label htmlFor="history-search" className="text-xs text-ink-muted">
              Search history
            </label>
            <input
              id="history-search"
              type="search"
              className="rounded bg-surface-raised px-2 py-1.5 text-sm outline-none focus-visible:ring-2 focus-visible:ring-accent"
              placeholder="Find words or translations"
              value={historySearch}
              onChange={(event) => setHistorySearch(event.currentTarget.value)}
            />
            <span role="status" className="text-xs text-ink-muted">
              {historySearch.trim() &&
                `${visibleHistory.length} ${visibleHistory.length === 1 ? "matching row" : "matching rows"}`}
            </span>
          </div>
          <SegmentHistory
            audioAvailableFromMs={
              captureState
                ? Math.max(0, captureState.capturedMs - captureState.bufferedMs)
                : 0
            }
            segments={visibleHistory}
            isSearching={historySearch.trim().length > 0}
            onPlay={onPlay}
            onTranslate={translation.request}
            isTranslating={isSegmentTranslating}
            canTranslate={canTranslate}
            onSaveWord={onSaveWord}
            savingWord={savingWord}
            onRetranslate={onRetranslate}
            onPinChange={handleHistoryPinChange}
          />
        </TabPanel>

        <TabPanel
          id="vocab"
          className="min-h-0 flex-1 overflow-y-auto outline-none"
        >
          <VocabList
            items={vocab}
            totalCount={vocabCount}
            hasMore={hasMoreVocabItems}
            loadingMore={loadingMoreVocab}
            onLoadMore={() => void loadMoreVocab()}
            exporting={exporting}
            message={vocabMessage}
            onExport={(ids) => void onExport(ids)}
            onRemove={(id) => {
              void removeVocab({ variables: { id } }).then(() =>
                refreshVocab(),
              );
            }}
          />
        </TabPanel>
        <TabPanel
          id="settings"
          className="min-h-0 flex-1 overflow-y-auto outline-none"
        >
          <SettingsPanel />
          {captureState && (
            <details className="mt-6 border-t border-white/10 pt-4 text-xs text-ink-muted">
              <summary className="w-fit cursor-pointer rounded outline-none focus-visible:ring-2 focus-visible:ring-accent">
                Runtime details
              </summary>
              <dl className="mt-3 grid grid-cols-[auto_1fr] gap-x-6 gap-y-2">
                <dt>Speech recognition</dt>
                <dd>{captureState.asrEngine}</dd>
                {captureState.refiner && (
                  <>
                    <dt>Refinement</dt>
                    <dd>{captureState.refiner}</dd>
                  </>
                )}
                <dt>Sample rate</dt>
                <dd>{captureState.sampleRate.toLocaleString()} Hz</dd>
                <dt>Audio retention</dt>
                <dd>Up to {formatDuration(captureState.ringSeconds * 1000)}</dd>
              </dl>
            </details>
          )}
        </TabPanel>
      </Tabs>

      {/* biome-ignore lint/a11y/useMediaCaption: the clip replays a line whose text is already on screen */}
      <audio ref={audioRef} hidden />
    </div>
  );
}
