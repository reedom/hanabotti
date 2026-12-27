/** Whether news reach this page now. A page in a browser hears nothing while the user does not see it. */
export const isAwake = () => window.hanabottiEvents !== undefined || document.visibilityState === "visible";

/**
 * Reports changes of the service, and when the connection to it is lost. Starts with a change, to load the first time.
 *
 * WebKit opens at most 6 connections to the service for all pages together, and so does Chrome. A stream for each page
 * would use them up, and nothing would load any more. So the pages of the app share its stream, and a page in a browser
 * has one only while the user sees it. Each new stream reports a change, for what the page has missed.
 */
export function listen(onChange: () => void, onLose: () => void): () => void {
  const shared = window.hanabottiEvents;
  if (shared) {
    shared.addEventListener("changed", onChange);
    shared.addEventListener("lost", onLose);
    onChange();
    return () => {
      shared.removeEventListener("changed", onChange);
      shared.removeEventListener("lost", onLose);
    };
  }
  let events: EventSource | null = null;
  const close = () => {
    events?.close();
    events = null;
  };
  const follow = () => {
    if (!isAwake()) return close();
    if (events) return;
    events = new EventSource("/api/events?client=web");
    events.addEventListener("open", onChange);
    events.addEventListener("changed", onChange);
    events.addEventListener("error", onLose);
  };
  follow();
  if (!isAwake()) onChange();
  document.addEventListener("visibilitychange", follow);
  return () => {
    document.removeEventListener("visibilitychange", follow);
    close();
  };
}
