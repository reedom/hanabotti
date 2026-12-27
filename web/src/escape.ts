type Press = Pick<KeyboardEvent, "key" | "keyCode" | "isComposing" | "preventDefault">;

/**
 * Whether the user pressed Escape. Only for a caller that then closes or ends something: macOS ends full screen with
 * one that the page does not take. One that belongs to a conversion never gets that far, and closes nothing.
 */
export function takesEscape(event: Press): boolean {
  // WebKit reports the key that ends a conversion with the key code 229 only.
  if (event.key !== "Escape" || event.isComposing || event.keyCode === 229) return false;
  event.preventDefault();
  return true;
}

/** Closes the dialog in front with Escape, wherever the focus is. With the key taken, the browser does not do that itself. */
export function watchDialogs(page: Document): () => void {
  const press = (event: KeyboardEvent) => {
    // The rest of a long press belongs to what it has closed already.
    if (event.key === "Escape" && event.repeat) return event.preventDefault();
    const dialog = [...page.querySelectorAll<HTMLDialogElement>("dialog[open]")].at(-1);
    if (!dialog || !takesEscape(event)) return;
    // The same key puts away what lies below.
    event.stopPropagation();
    dialog.close();
  };
  page.addEventListener("keydown", press, true);
  return () => page.removeEventListener("keydown", press, true);
}
