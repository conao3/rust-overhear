/**
 * バックエンドの接続情報。
 *
 * Tauri は起動時に生成したトークンとポートを window.__OVERHEAR__ で渡す。
 * vite dev で単体起動するときは環境変数 (または既定値) を使う。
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

const env =
  typeof import.meta !== "undefined" && import.meta.env ? import.meta.env : {};

const fallback: OverhearEndpoint = {
  graphql: env.VITE_OVERHEAR_GRAPHQL ?? "http://127.0.0.1:4747/graphql",
  websocket: env.VITE_OVERHEAR_WS ?? "ws://127.0.0.1:4747/graphql",
  token: env.VITE_OVERHEAR_TOKEN ?? null,
};

export const endpoint: OverhearEndpoint =
  (typeof window !== "undefined" ? window.__OVERHEAR__ : undefined) ?? fallback;

/** GraphQL には音声バイナリを載せないため、実体はこちらから取る。 */
export function audioUrl(path: string): string {
  return new URL(path, endpoint.graphql).toString();
}

export class AudioUnavailableError extends Error {}

/**
 * segment の音声を取得して blob URL にする。
 *
 * `<audio src>` は Authorization ヘッダを付けられないので、fetch で取ってから
 * 再生する。トークンを URL のクエリに載せない方針。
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
      "この音声は保持期間を過ぎたため、再生できません",
    );
  }
  if (!res.ok) {
    throw new Error(`音声を取得できない (HTTP ${res.status})`);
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
    minutes > 0 ? `${minutes}分` : "",
    remainder > 0 || minutes === 0 ? `${remainder}秒` : "",
  ].join("");
}
