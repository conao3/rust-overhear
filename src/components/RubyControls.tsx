import { useEffect, useState } from "react";
import {
  Label,
  Slider,
  SliderOutput,
  SliderThumb,
  SliderTrack,
  Switch,
} from "react-aria-components";

import { useRuby } from "../lib/ruby";

export function RubyControls() {
  const { settings, save, saving, error } = useRuby();
  const [size, setSize] = useState(75);
  const savedSize = settings?.size;
  useEffect(() => {
    if (savedSize !== undefined) setSize(savedSize);
  }, [savedSize]);
  if (!settings)
    return (
      <p role="status" className="text-sm text-ink-muted">
        {error ?? "Loading ruby settings…"}
      </p>
    );
  return (
    <section className="flex flex-col gap-3">
      <h2 className="text-sm font-semibold">Japanese ruby</h2>
      <Switch
        isSelected={settings.enabled}
        isDisabled={saving}
        onChange={(enabled) =>
          void save({ ...settings, enabled }).catch(() => {})
        }
        className="group flex w-fit cursor-pointer items-center gap-3 text-sm outline-none data-[disabled]:opacity-50"
      >
        <span className="flex h-5 w-9 items-center rounded-full bg-white/20 p-0.5 group-data-[selected]:bg-accent group-data-[focus-visible]:ring-2 group-data-[focus-visible]:ring-accent">
          <span className="h-4 w-4 rounded-full bg-white group-data-[selected]:translate-x-4" />
        </span>
        Show Japanese ruby on highlighted words
      </Switch>
      <label className="flex items-center gap-3 text-sm">
        <span className="w-32 text-ink-muted">Word level</span>
        <select
          aria-label="Word level"
          value={settings.knownWords}
          disabled={saving}
          onChange={(event) =>
            void save({
              ...settings,
              knownWords: Number(event.target.value),
            }).catch(() => {})
          }
          className="rounded bg-surface-raised px-2 py-1 outline-none focus-visible:ring-2 focus-visible:ring-accent"
        >
          {[0, 1000, 2000, 3000, 5000, 10000].map((count) => (
            <option key={count} value={count}>
              {count === 0
                ? "All words"
                : `I know the top ${count.toLocaleString()} words`}
            </option>
          ))}
        </select>
      </label>
      <Slider
        value={size}
        onChange={(value) => setSize(value as number)}
        onChangeEnd={(value) =>
          void save({ ...settings, size: value as number }).catch(() => {})
        }
        minValue={40}
        maxValue={150}
        step={5}
        isDisabled={saving}
        className="flex max-w-sm flex-col gap-2"
      >
        <div className="flex justify-between text-sm">
          <Label className="text-ink-muted">Ruby size</Label>
          <SliderOutput>{size}%</SliderOutput>
        </div>
        <SliderTrack className="relative h-6">
          <div className="absolute top-1/2 h-1 w-full -translate-y-1/2 rounded bg-white/20" />
          <SliderThumb className="top-1/2 h-4 w-4 rounded-full bg-accent outline-none data-[focus-visible]:ring-2 data-[focus-visible]:ring-white" />
        </SliderTrack>
      </Slider>
      <p className="text-xs leading-relaxed text-ink-muted">
        Words beyond your level show a gloss from the English-Japanese
        dictionary. Levels come from a fixed frequency list built from English
        movie and TV subtitles, so a word always keeps the same rank.
      </p>
      <p className="text-xs leading-relaxed text-ink-muted">
        Words you are learning that have no Japanese gloss appear in red, except
        known words and explanations of contractions. Settings apply to the
        caption bar and Studio and are kept for the next launch.
      </p>
      <p className="text-xs text-ink-muted">
        Colors: <span className="text-emerald-300">top 3,000</span>,{" "}
        <span className="text-purple-300">top 5,000</span>,{" "}
        <span className="text-amber-300">rarer</span>,{" "}
        <span data-ruby-level="missing">no gloss</span>
      </p>
      {error && (
        <p role="alert" className="text-xs text-amber-300">
          Could not save: {error}. Choose the setting again.
        </p>
      )}
    </section>
  );
}
