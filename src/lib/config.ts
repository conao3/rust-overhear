/**
 * Backend endpoint discovery and audio clip fetching helpers.
 *
 * Tauri injects the runtime port and token into `window.__OVERHEAR__`;
 * standalone Vite development falls back to environment variables or localhost defaults.
 */
export type OverhearEndpoint = {
  graphql: string;
  websocket: string;
  token: string | null;
};

declare global {
  interface Window {
    __OVERHEAR__?: OverhearEndpoint;
  }
}

const env: Partial<Record<string, string>> =
  typeof import.meta !== "undefined" && import.meta.env ? import.meta.env : {};

const fallback: OverhearEndpoint = {
  graphql: env.VITE_OVERHEAR_GRAPHQL ?? "http://127.0.0.1:4747/graphql",
  websocket: env.VITE_OVERHEAR_WS ?? "ws://127.0.0.1:4747/graphql",
  token: env.VITE_OVERHEAR_TOKEN ?? null,
};

export const endpoint: OverhearEndpoint =
  (typeof window !== "undefined" ? window.__OVERHEAR__ : undefined) ?? fallback;

/** Resolve a relative audio path against the GraphQL server origin. */
export function audioUrl(path: string): string {
  return new URL(path, endpoint.graphql).toString();
}

export class AudioUnavailableError extends Error {}

/**
 * Fetch a segment WAV clip using the Bearer header and return an object URL.
 *
 * `<audio src>` cannot attach an `Authorization` header directly, so clips are
 * fetched into a Blob to avoid placing bearer tokens in URL query parameters.
 */
export async function fetchAudioObjectUrl(
  path: string,
  signal?: AbortSignal,
): Promise<string> {
  const res = await fetch(audioUrl(path), {
    signal,
    headers: endpoint.token
      ? { Authorization: `Bearer ${endpoint.token}` }
      : {},
  });
  if (res.status === 404) {
    throw new AudioUnavailableError(
      "This audio is no longer kept and cannot be replayed",
    );
  }
  if (!res.ok) {
    throw new Error(`Could not fetch the audio (HTTP ${res.status})`);
  }
  return URL.createObjectURL(await res.blob());
}

export function formatMs(ms: number): string {
  const total = Math.floor(ms / 1000);
  const m = Math.floor(total / 60);
  const s = total % 60;
  return `${m}:${String(s).padStart(2, "0")}`;
}

export function formatDuration(ms: number): string {
  const seconds = Math.max(0, Math.floor(ms / 1000));
  const minutes = Math.floor(seconds / 60);
  const remainder = seconds % 60;
  return [
    minutes > 0 ? `${minutes} min` : "",
    remainder > 0 || minutes === 0 ? `${remainder} sec` : "",
  ]
    .filter(Boolean)
    .join(" ");
}
