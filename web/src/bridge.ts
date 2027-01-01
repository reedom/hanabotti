import type { Answer } from "./generated/Answer";
import type { PullKey } from "./generated/PullKey";
import type { Quote } from "./generated/Quote";
import type { Shown } from "./generated/Shown";
import type { ReachBy } from "./generated/ReachBy";
import type { Step } from "./generated/Step";
import { encode, type Picture } from "./pictures";
import type { ProductionBody } from "./production";
import type { TopicAt } from "./topics";

/** `pictures` are what the user pasted, in the Base64 for URLs. */
type Message =
  | { action: "answer"; body: { question: number; answer: Answer; seen: number[]; pictures: string[] } }
  | { action: "comment"; body: { question: number; text: string; quote?: Quote; /** The marked part of a picture, in Base64. */ picture?: string; pictures: string[] } }
  /** `id` stays the same when the same words and pictures go out again, so that they arrive once. */
  | { action: "instruct"; body: { work: number; text: string; id: string; quote?: Quote; picture?: string; pictures: string[]; /** The thread that it goes on with. Without it, it begins one. */ topic?: TopicAt } }
  /** Ends a project or a work of its own, or closes its tabs again. */
  | { action: "close" | "reopen"; body: { work: number } }
  /** Stops everything that moves by itself in all works. */
  | { action: "stop"; body: Record<string, never> }
  /** `round` is the stop that the user sees. */
  | { action: "resume"; body: { round: number } }
  /** Opens System Settings. */
  | { action: "notice_settings"; body: Record<string, never> }
  | { action: "reach"; body: ReachBody }
  /** Changes what is left to do until something is in production. Older versions of the app do not send it. */
  | { action: "production"; body: ProductionBody };
type ReachBody = {
  /** `reach` is null for that of the work. A shared one leaves alone what has a reach of its own. */
  pulls: (PullKey & { reach: Step | null; by: ReachBy; is_shared: boolean })[];
  /** How far the pull requests go that it makes from now on. */
  build?: { id: number; reach: Step };
  task?: { id: number; reach: Step | null };
  /** Lets one pull request go on although it changes these files, which the user has seen. Null takes it back. */
  outside?: PullKey & { paths: string[] | null };
  /** How far the works go that begin from now on without a question to the user. */
  first?: Step;
  /** For all of a project or of a work of its own. Null takes back what an agent made shorter. */
  work?: { id: number; reach: Step | null };
};
type Handler = { postMessage: (message: Message) => Promise<string | null> };

declare global {
  interface Window {
    webkit?: { messageHandlers?: { hanabotti?: Handler } };
    /** The Mac app puts it there and passes on what the service reports. Older versions of the app do not. */
    hanabottiEvents?: EventTarget;
    /** Whether macOS shows the notices of the app. The app reports a change as `permission`. */
    hanabottiPermission?: string;
    /** What opening an item from a notice came to, when something is left for the user to do. The app reports it as `shown`. */
    hanabottiShown?: Shown;
  }
}

const handler = () => window.webkit?.messageHandlers?.hanabotti;

/** Only the Mac app can answer, instruct an agent, end a project, or change how far a pull request goes. It adds the key, which the page never sees. */
export const isInApp = () => handler() !== undefined;

/** Returns the reason when that fails. */
export async function send(message: Message): Promise<string | null> {
  try {
    return (await handler()?.postMessage(message)) ?? null;
  } catch {
    return "アプリから送れなかった。アプリが古いときは、新しくすると送れる";
  }
}

/** Sends what the user wrote with their pictures. One that cannot be read counts as a failure, like the rest. */
export async function sendWith(pictures: Picture[], message: (encoded: string[]) => Message): Promise<string | null> {
  let encoded: string[];
  try {
    encoded = await Promise.all(pictures.map(encode));
  } catch {
    return "付けた画像を読めなかったので、送っていない。外して付け直すと送れる";
  }
  return send(message(encoded));
}

const PERMISSION_PROBLEMS: Record<string, string> = {
  refused: "通知が許可されていないので、質問が届いても知らせられない",
  mute: "通知の音が切られているので、質問が届いても音が鳴らない",
  hidden: "通知の表示が切られているので、質問が届いても画面に出ない",
  unnoticeable: "通知の表示と音が切られているので、質問が届いても気づけない",
};

/** What keeps the user from noticing a question. Null in a browser and in older versions of the app, which tell nothing. */
export const noticeProblem = (): string | null => PERMISSION_PROBLEMS[window.hanabottiPermission ?? ""] ?? null;

export function onPermission(listener: () => void): () => void {
  window.hanabottiEvents?.addEventListener("permission", listener);
  return () => window.hanabottiEvents?.removeEventListener("permission", listener);
}

/** The app may have put it there before the page was drawn. Each one is heard once. */
export function onShown(listener: (shown: Shown) => void): () => void {
  const take = () => {
    const shown = window.hanabottiShown;
    if (!shown) return;
    window.hanabottiShown = undefined;
    listener(shown);
  };
  take();
  window.hanabottiEvents?.addEventListener("shown", take);
  return () => window.hanabottiEvents?.removeEventListener("shown", take);
}
