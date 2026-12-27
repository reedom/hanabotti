import type { PromptAnswer } from "./generated/PromptAnswer";
import type { Question } from "./generated/Question";
import { countOf } from "./pictures";
import { draftKey } from "./questions";

/** The conversation with an agent, or the questions that wait for the user. */
export type Side = "talk" | "asks";

/** What shows at the right of every page. */
export type TrayState = { side: Side; isOpen: boolean; width: number; isLarge: boolean };

/** The buttons at the top fit in it. The style sheet has the same number. */
export const MIN_WIDTH = 352;
/** What the page keeps at least: the menu of a project and a readable line. */
export const ROOM_FOR_PAGE = 508;

/** From what the browser has stored. In a narrow window the tray covers the page, so it opens only when asked. */
export function trayFrom(stored: string | null, isWide: boolean): TrayState {
  const fallback: TrayState = { side: "asks", isOpen: isWide, width: 420, isLarge: false };
  try {
    const { side, isOpen, width, isLarge } = JSON.parse(stored ?? "{}") as Partial<TrayState>;
    if (typeof isOpen !== "boolean" || typeof width !== "number" || typeof isLarge !== "boolean") return fallback;
    // It is missing from before there was a conversation.
    return { side: side === "talk" ? "talk" : "asks", isOpen, width, isLarge };
  } catch {
    return fallback;
  }
}

/** `width` is what shows now. */
export const widened = (width: number, by: number, windowWidth: number) =>
  Math.max(MIN_WIDTH, Math.min(width + by, windowWidth - ROOM_FOR_PAGE));

type KeyPress = {
  key: string;
  keyCode: number;
  isComposing: boolean;
  metaKey: boolean;
  ctrlKey: boolean;
  altKey: boolean;
  repeat: boolean;
  /** Something that takes text has the focus. */
  isTyping: boolean;
};

export function keyAction({ key, keyCode, isComposing, metaKey, ctrlKey, altKey, repeat, isTyping }: KeyPress): Side | "close" | "search" | null {
  // WebKit reports the key that ends a conversion with the key code 229 only.
  if (isComposing || keyCode === 229 || metaKey || ctrlKey || altKey || repeat) return null;
  if (isTyping) return null;
  if (key === "Escape") return "close";
  if (key === "/") return "search";
  return key === "a" ? "asks" : key === "t" ? "talk" : null;
}

/** Whether the user has begun to answer. `read` gets what the browser has stored. */
export function hasDraft(question: Question, read: (key: string) => string | null): boolean {
  const stored = <T,>(field: string): T | null => {
    const value = read(draftKey(question.id, field));
    return value === null ? null : (JSON.parse(value) as T);
  };
  const isWritten = (text: string | null) => text !== null && text.trim() !== "";
  const message = stored<string>("text");
  return (
    (message !== null && message !== (question.sending?.text ?? question.draft?.text)) ||
    ["answers", "comment", "quoted"].some((field) => countOf(draftKey(question.id, field), read) > 0) ||
    isWritten(stored("comment")) ||
    isWritten(stored("quoted")) ||
    isWritten(stored("reason")) ||
    (stored<PromptAnswer[]>("answers") ?? []).some(({ choices, text }) => choices.length > 0 || isWritten(text))
  );
}
