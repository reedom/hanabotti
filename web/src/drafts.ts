import { type KeyboardEvent, useEffect, useState } from "react";
import { isSubmit } from "./questions";

/** Keeps what the user has written when the page loads again. */
export function useDraft<T>(key: string, empty: T): [T, (value: T) => void] {
  const [value, setValue] = useState<T>(() => {
    const stored = localStorage.getItem(key);
    return stored === null ? empty : (JSON.parse(stored) as T);
  });
  // Another tab may show the same question, and send or change the draft.
  useEffect(() => {
    const follow = (event: StorageEvent) => {
      if (event.key === key) setValue(event.newValue === null ? empty : (JSON.parse(event.newValue) as T));
    };
    window.addEventListener("storage", follow);
    return () => window.removeEventListener("storage", follow);
  }, [key]);
  return [
    value,
    (next) => {
      setValue(next);
      localStorage.setItem(key, JSON.stringify(next));
    },
  ];
}

export const submitOn = (action: () => void) => (event: KeyboardEvent<HTMLTextAreaElement>) => {
  const { key, metaKey, keyCode, nativeEvent, repeat } = event;
  // The keys that sent the last one may still be down.
  if (repeat) return;
  if (isSubmit({ key, metaKey, keyCode, isComposing: nativeEvent.isComposing })) action();
};
