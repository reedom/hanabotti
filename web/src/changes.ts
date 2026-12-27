import type { ChangesBody } from "./generated/ChangesBody";
import type { FileChange } from "./generated/FileChange";
import type { PullCard } from "./generated/PullCard";
import type { PullKey } from "./generated/PullKey";
import type { WorkCard } from "./generated/WorkCard";

/** Only for the eye. No merge depends on it. */
export type FileKind = "screen" | "logic" | "test" | "words" | "settings" | "made";

export const KIND_NAMES: Record<FileKind, string> = {
  screen: "画面",
  logic: "処理",
  test: "テスト",
  words: "文書",
  settings: "設定",
  made: "自動で作られたファイル",
};
const KINDS = Object.keys(KIND_NAMES) as FileKind[];

const LOCKS = /(^|\/)(package-lock\.json|npm-shrinkwrap\.json|pnpm-lock\.yaml|yarn\.lock|bun\.lockb?|Cargo\.lock|go\.sum|poetry\.lock|uv\.lock|Pipfile\.lock|Gemfile\.lock|composer\.lock|Package\.resolved|gradle\.lockfile)$/;
const MADE = /(^|\/)(generated|__generated__|dist|node_modules)\/|\.pb\.go$|_pb2(_grpc)?\.pyi?$|\.min\.(js|css)$|\.generated\.\w+$/;
const TEST = /(^|\/)(tests?|__tests__|__snapshots__|e2e|fixtures|\w+Tests)\/|[._-](test|spec)\.\w+$|(^|\/)test_[^/]+$|(Test|Tests)\.\w+$|\.snap$/;
const WORDS = /\.(md|mdx|rst|adoc|txt)$|(^|\/)(LICENSE|NOTICE)$/;
const SCREEN = /\.(tsx|jsx|vue|svelte|css|scss|sass|less|html|svg|png|jpe?g|gif|webp|ico|woff2?)$/i;
const SETTINGS = /\.(json|ya?ml|toml|ini|cfg|conf|env|plist|properties|lock)$|(^|\/)(Dockerfile|Makefile)[^/]*$|(^|\/)\.[^/]+$/;

export function kindOf(path: string): FileKind {
  if (LOCKS.test(path) || MADE.test(path)) return "made";
  if (TEST.test(path)) return "test";
  if (WORDS.test(path)) return "words";
  if (SCREEN.test(path)) return "screen";
  return SETTINGS.test(path) ? "settings" : "logic";
}

export function groupsOf(files: FileChange[]): { kind: FileKind; files: FileChange[] }[] {
  return KINDS.map((kind) => ({ kind, files: files.filter(({ path }) => kindOf(path) === kind) })).filter(({ files }) => files.length > 0);
}

export type Line = { kind: "place" | "added" | "removed" | "same" | "note"; before: number | null; after: number | null; text: string };

export function linesOf(patch: string): Line[] {
  let before = 0;
  let after = 0;
  return patch.split("\n").map((text): Line => {
    const place = /^@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@/.exec(text);
    if (place) {
      [before, after] = [Number(place[1]), Number(place[2])];
      return { kind: "place", before: null, after: null, text };
    }
    if (text.startsWith("+")) return { kind: "added", before: null, after: after++, text: text.slice(1) };
    if (text.startsWith("-")) return { kind: "removed", before: before++, after: null, text: text.slice(1) };
    if (text.startsWith("\\")) return { kind: "note", before: null, after: null, text: "ファイルの終わりに改行が無い" };
    return { kind: "same", before: before++, after: after++, text: text.slice(1) };
  });
}

/** Why no text shows. Null when there is one. */
export function withoutText({ patch, state, added, removed }: FileChange): string | null {
  if (patch !== null) return null;
  if (added + removed > 0) return "差分が大きいので、ここには出さない";
  return state === "renamed" ? "場所か名前だけが変わった。中身は同じ" : "画像など、文字で比べられないか、中身の無い変更";
}

const isSame = (one: PullKey, other: PullKey) => one.repo === other.repo && one.number === other.number;

export const cardOf = (pull: PullKey, work: WorkCard | null): PullCard | null => work?.pulls.find((card) => isSame(card, pull)) ?? null;

export const workOfPull = (pull: PullKey, works: WorkCard[]): WorkCard | null => works.find((work) => cardOf(pull, work) !== null) ?? null;

/** `head` is the commit that the service knew when the page read GitHub, and `latest` the one that it knows now. */
export function commits({ changes, head, explanation }: ChangesBody, latest: string | null): { isOldTold: boolean; isPushed: boolean } {
  const shown = changes?.head ?? latest ?? head;
  return {
    isOldTold: explanation !== null && shown !== null && explanation.head !== shown,
    // GitHub may have told the page about a commit before the service looked again.
    isPushed: latest !== null && latest !== head && latest !== changes?.head,
  };
}

export const changesUrl = ({ repo, number }: PullKey) => `/pulls/${repo}/${number}`;

export function pullOfPath(path: string): PullKey | null {
  const found = /^\/pulls\/([\w.-]+\/[\w.-]+)\/(\d+)$/.exec(path);
  return found?.[1] ? { repo: found[1], number: Number(found[2]) } : null;
}
