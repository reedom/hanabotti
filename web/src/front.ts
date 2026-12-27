import { useEffect, useState } from "react";

/** Whether the user can see this window now. A window behind others may still be drawn. */
export const isInFront = () => document.visibilityState === "visible" && document.hasFocus();

/** Changes when the user comes back to the window. */
export function useReturns(): number {
  const [returns, setReturns] = useState(0);
  useEffect(() => {
    const follow = () => setReturns((returns) => returns + 1);
    addEventListener("focus", follow);
    document.addEventListener("visibilitychange", follow);
    return () => {
      removeEventListener("focus", follow);
      document.removeEventListener("visibilitychange", follow);
    };
  }, []);
  return returns;
}
