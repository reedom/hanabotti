import type { Progress } from "./peers";

/** Moves while the agent works on the instruction. The words say it too, so it is for the eyes only. */
export const Working = ({ progress }: { progress: Progress | null }) => progress?.isWorking && <span className="working" aria-hidden="true" />;
