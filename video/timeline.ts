import type { Scene } from "./scenes.ts";

/** A stretch of the film, in seconds. Everything between two parts is cut out. */
export type Part = { scene: string; from: number; to: number; /** Nobody does anything, so it may run faster. */ isWait: boolean };
/** A part in the video. It holds its last picture when the film is over before `end`. */
export type Piece = { scene: string; start: number; end: number; speed: number; film: { from: number; to: number } | null };

/** More than this, and the viewer does not get to the end. */
const LETTERS_PER_SECOND = 6.5;

export const ease = (part: number) => { const x = Math.min(1, Math.max(0, part)); return x * x * (3 - 2 * x); };
const lengthOf = ({ from, to }: Part) => to - from;
const sum = (numbers: number[]) => numbers.reduce((total, one) => total + one, 0);

export function lay(scenes: Scene[], parts: Part[]): Piece[] {
  const pieces: Piece[] = [];
  let start = 0;
  for (const { name, seconds } of scenes) {
    const end = start + seconds;
    const own = parts.filter(({ scene }) => scene === name);
    const waiting = sum(own.filter(({ isWait }) => isWait).map(lengthOf));
    const left = seconds - sum(own.filter(({ isWait }) => !isWait).map(lengthOf));
    if (left < 0 || (waiting > 0 && left === 0)) throw new Error(`${name} needs ${(seconds - left).toFixed(1)} seconds and more, and has ${seconds}`);
    if (own.length === 0) pieces.push({ scene: name, start, end, speed: 1, film: null });
    for (const [index, part] of own.entries()) {
      const isLast = index === own.length - 1;
      const share = part.isWait ? (left * lengthOf(part)) / waiting : lengthOf(part);
      const until = isLast ? end : start + share;
      pieces.push({ scene: name, start, end: until, speed: part.isWait ? Math.max(1, lengthOf(part) / share) : 1, film: { from: part.from, to: part.to } });
      start = until;
    }
    start = end;
  }
  return pieces;
}

export const pieceAt = (pieces: Piece[], at: number): Piece => pieces.find(({ end }) => at < end) ?? pieces[pieces.length - 1];

/** Null in a scene that is drawn. */
export function filmAt(pieces: Piece[], at: number): number | null {
  const { start, speed, film } = pieceAt(pieces, at);
  return film && Math.min(film.to, film.from + (at - start) * speed);
}

function stamp(seconds: number): string {
  // Before it is split, because the sum of the scenes may be a little less than a whole second.
  const all = Math.round(seconds * 1000);
  const whole = Math.floor(all / 1000);
  const two = (number: number) => String(number).padStart(2, "0");
  return `${two(Math.floor(whole / 3600))}:${two(Math.floor(whole / 60) % 60)}:${two(whole % 60)},${String(all % 1000).padStart(3, "0")}`;
}

/** As an SRT file. */
export function subtitles(scenes: Scene[]): string {
  let start = 0;
  const entries = scenes.map(({ name, seconds, caption }, index) => {
    if (caption.length / seconds > LETTERS_PER_SECOND) throw new Error(`${name}: ${caption.length} letters are too many for ${seconds} seconds`);
    const from = start;
    start += seconds;
    return `${index + 1}\n${stamp(from)} --> ${stamp(start)}\n${caption}\n`;
  });
  return entries.join("\n");
}
