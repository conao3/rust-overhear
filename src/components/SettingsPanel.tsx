/**
 * Studio Settings tab for target language, Ollama model, refinement, and cloud API keys.
 *
 * Persistence lives on the server (`settings.json` and Secret Service); this panel
 * submits mutations and renders the returned state. Secret values are write-only and
 * reported back solely as boolean `configured` flags.
 */
import { useMutation, useQuery } from "@apollo/client/react";
import { useEffect, useState } from "react";
import {
  Button,
  Input,
  Label,
  ListBox,
  ListBoxItem,
  Popover,
  Select,
  SelectValue,
  TextField,
  Switch,
} from "react-aria-components";

import {
  PREFERENCES,
  CAPTURE_STATE,
  SET_REFINEMENT_ENABLED,
  SET_API_KEY,
  SET_OLLAMA_MODEL,
  SET_TARGET_LANG,
  TRANSLATION_ENGINES,
} from "../lib/queries";
import { RubyControls } from "./RubyControls";
import type { Preferences } from "../lib/types";

const LANGUAGES = [
  { id: "ja", label: "Japanese" },
  { id: "en", label: "English" },
  { id: "zh", label: "Chinese" },
  { id: "ko", label: "Korean" },
  { id: "es", label: "Spanish" },
  { id: "fr", label: "French" },
  { id: "de", label: "German" },
];

const ENGINE_NAMES: Record<string, string> = {
  deepl: "DeepL",
  google: "Google Cloud Translation",
};

const buttonClass =
  "rounded bg-white/10 px-2 py-1 text-sm outline-none data-[disabled]:opacity-50 data-[focus-visible]:ring-2 data-[focus-visible]:ring-accent data-[hovered]:bg-white/15";
const itemClass =
  "cursor-pointer rounded px-2 py-1.5 text-sm outline-none data-[focused]:bg-accent/25";

type Choice = { id: string; label: string };

function Picker({
  label,
  choices,
  selected,
  onChange,
}: {
  label: string;
  choices: Choice[];
  selected: string;
  onChange: (id: string) => void;
}) {
  return (
    <Select
      selectedKey={selected}
      onSelectionChange={(key) => onChange(String(key))}
      className="flex items-center gap-3"
    >
      <Label className="w-32 text-sm text-ink-muted">{label}</Label>
      <Button className={buttonClass}>
        <SelectValue />
      </Button>
      <Popover className="max-h-80 overflow-y-auto rounded-lg border border-white/10 bg-surface-raised p-1 shadow-xl">
        <ListBox className="outline-none" items={choices}>
          {(choice) => (
            <ListBoxItem
              id={choice.id}
              textValue={choice.label}
              className={itemClass}
            >
              {choice.label}
            </ListBoxItem>
          )}
        </ListBox>
      </Popover>
    </Select>
  );
}

function ApiKeyRow({
  engineId,
  configured,
  onSave,
  saving,
}: {
  engineId: string;
  configured: boolean;
  onSave: (engineId: string, key: string | null) => Promise<void>;
  saving: boolean;
}) {
  const [draft, setDraft] = useState("");
  return (
    <div className="flex flex-wrap items-center gap-x-3 gap-y-2">
      <TextField
        type="password"
        value={draft}
        onChange={setDraft}
        className="flex min-w-0 max-w-107 grow basis-60 items-center gap-3"
      >
        <Label className="w-32 shrink-0 text-sm text-ink-muted">
          {ENGINE_NAMES[engineId] ?? engineId}
        </Label>
        <Input
          placeholder={
            configured ? "Saved (enter a new key to replace it)" : "API key"
          }
          className="min-w-0 flex-1 rounded bg-white/5 px-2 py-1 text-sm outline-none ring-1 ring-white/10 data-[focused]:ring-accent"
        />
      </TextField>
      <div className="flex shrink-0 items-center gap-3 whitespace-nowrap">
        <Button
          className={buttonClass}
          isDisabled={saving || draft.trim() === ""}
          onPress={() => void onSave(engineId, draft).then(() => setDraft(""))}
        >
          Save
        </Button>
        {configured && (
          <Button
            className={buttonClass}
            isDisabled={saving}
            onPress={() => void onSave(engineId, null)}
          >
            Delete
          </Button>
        )}
        <span
          className={
            configured
              ? "text-xs text-emerald-300"
              : "text-xs text-ink-muted/70"
          }
        >
          {configured ? "Saved" : "Not set"}
        </span>
      </div>
    </div>
  );
}

export function SettingsPanel() {
  const { data, startPolling, stopPolling } = useQuery<{
    preferences: Preferences;
  }>(PREFERENCES);
  const [
    setRefinementEnabled,
    { loading: savingRefinement, error: refinementMutationError },
  ] = useMutation(SET_REFINEMENT_ENABLED, {
    refetchQueries: [PREFERENCES, CAPTURE_STATE],
    awaitRefetchQueries: true,
  });
  // Refetch preferences and engine availability after mutations.
  const refresh = { refetchQueries: [PREFERENCES, TRANSLATION_ENGINES] };
  const [setTargetLang] = useMutation(SET_TARGET_LANG, refresh);
  const [setOllamaModel] = useMutation(SET_OLLAMA_MODEL, refresh);
  const [setApiKey, { loading: savingKey }] = useMutation(SET_API_KEY, refresh);
  const [message, setMessage] = useState<string | null>(null);

  const prefs = data?.preferences;
  const startingRefinement =
    prefs?.refinementEnabled &&
    !prefs.refinementReady &&
    !prefs.refinementError;
  useEffect(() => {
    if (startingRefinement) startPolling(1000);
    else stopPolling();
    return stopPolling;
  }, [startingRefinement, startPolling, stopPolling]);
  if (!prefs) {
    return <p className="text-sm text-ink-muted">Loading…</p>;
  }

  const models: Choice[] = prefs.ollamaModels.map((m) => ({ id: m, label: m }));
  if (!models.some((m) => m.id === prefs.ollamaModel)) {
    models.unshift({
      id: prefs.ollamaModel,
      label: `${prefs.ollamaModel} (not pulled)`,
    });
  }

  const saveKey = async (engineId: string, key: string | null) => {
    setMessage(null);
    try {
      await setApiKey({ variables: { engineId, key } });
      setMessage(
        key === null
          ? `Deleted the ${ENGINE_NAMES[engineId]} key`
          : `Saved the ${ENGINE_NAMES[engineId]} key`,
      );
    } catch (err) {
      setMessage(
        `Could not save the key (${err instanceof Error ? err.message : String(err)})`,
      );
    }
  };

  return (
    <div className="flex flex-col gap-6">
      <RubyControls />
      <section className="flex flex-col gap-3">
        <h2 className="text-sm font-semibold">Speech recognition</h2>
        <Switch
          isSelected={prefs.refinementEnabled}
          isDisabled={savingRefinement || !prefs.refinementAvailable}
          onChange={(enabled) =>
            void setRefinementEnabled({ variables: { enabled } }).catch(
              () => {},
            )
          }
          aria-describedby="refinement-description"
          className="group flex w-fit cursor-pointer items-center gap-3 text-sm outline-none data-[disabled]:cursor-default data-[disabled]:opacity-50"
        >
          <span className="flex h-5 w-9 shrink-0 items-center rounded-full bg-white/20 p-0.5 group-data-[selected]:bg-accent group-data-[focus-visible]:ring-2 group-data-[focus-visible]:ring-accent group-data-[focus-visible]:ring-offset-2 group-data-[focus-visible]:ring-offset-surface">
            <span className="h-4 w-4 rounded-full bg-white group-data-[selected]:translate-x-4" />
          </span>
          Refine subtitles
          <span className="text-xs text-ink-muted">
            {prefs.refinementEnabled ? "On" : "Off"}
          </span>
        </Switch>
        <p
          id="refinement-description"
          className="text-xs leading-relaxed text-ink-muted"
        >
          Analyzes the audio again after each utterance to correct words and
          punctuation. This uses more CPU. Live subtitles, the dictionary, and
          replay work without it. The setting is kept for the next launch.
        </p>
        {startingRefinement && (
          <p role="status" className="text-xs text-ink-muted">
            Loading the refinement model…
          </p>
        )}
        {!prefs.refinementAvailable && (
          <p className="text-xs text-ink-muted">
            Refinement is unavailable with the current launch options.
          </p>
        )}
        {(refinementMutationError || prefs.refinementError) && (
          <p role="alert" className="text-xs text-amber-300">
            Could not change or run refinement:{" "}
            {refinementMutationError?.message ?? prefs.refinementError}
          </p>
        )}
      </section>
      <section className="flex flex-col gap-3">
        <h2 className="text-sm font-semibold">Translation</h2>
        <Picker
          label="Target language"
          choices={LANGUAGES}
          selected={prefs.targetLang}
          onChange={(lang) => void setTargetLang({ variables: { lang } })}
        />
        <Picker
          label="Ollama model"
          choices={models}
          selected={prefs.ollamaModel}
          onChange={(model) => void setOllamaModel({ variables: { model } })}
        />
        {prefs.ollamaModels.length === 0 && (
          <p className="text-xs text-ink-muted">
            Could not reach Ollama. Start `ollama serve` and pull a model.
          </p>
        )}
      </section>

      <section className="flex flex-col gap-3">
        <h2 className="text-sm font-semibold">Cloud translation API keys</h2>
        <p className="text-xs text-ink-muted">
          Keys are stored in Secret Service (such as gnome-keyring). These
          engines send subtitle text to an external service.
        </p>
        {prefs.apiKeys.map((k) => (
          <ApiKeyRow
            key={k.engineId}
            engineId={k.engineId}
            configured={k.configured}
            onSave={saveKey}
            saving={savingKey}
          />
        ))}
        {message && <p className="text-sm text-ink-muted">{message}</p>}
      </section>
    </div>
  );
}
