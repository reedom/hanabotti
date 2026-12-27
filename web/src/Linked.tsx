import { createContext, type ReactNode, useContext, useMemo } from "react";
import type { BoardBody } from "./generated/BoardBody";
import type { PullKey } from "./generated/PullKey";
import { besideThePage, type Known, knownAbout, knownIn, type Link, numbersIn, withLinks } from "./links";

const Context = createContext<Known>(knownIn([], null));

const NONE: [number, string][] = [];

const TerminalName = createContext("Rex");

/** The app with the tabs of the agents, as the settings name it. */
export const useTerminalName = () => useContext(TerminalName);

/** Tells the texts below which tickets, pull requests and questions there are. `more` has questions that show elsewhere than beside the page. */
export function Links({ body, more = NONE, children }: { body: BoardBody | null; more?: [number, string][]; children: ReactNode }) {
  const known = useMemo(
    () => knownIn(body?.works ?? [], body?.linear_workspace ?? null, [...besideThePage(body?.questions ?? []), ...more]),
    [body, more],
  );
  return (
    <TerminalName value={body?.terminal ?? "Rex"}>
      <Context value={known}>{children}</Context>
    </TerminalName>
  );
}

/** The texts below are about this work, or only about one pull request. That decides what a number alone means. */
export function LinksOf({ work, pull, children }: { work?: number; pull?: PullKey; children: ReactNode }) {
  const known = useContext(Context);
  const value = useMemo(() => (pull ? { ...known, home: [pull] } : work === undefined ? known : knownAbout(known, work)), [known, work, pull]);
  return <Context value={value}>{children}</Context>;
}

export const LinkTo = ({ link }: { link: Pick<Link, "url" | "name" | "isHere"> }) => (
  <a href={link.url} {...(!link.isHere && { target: "_blank", rel: "noreferrer" })}>
    {link.name}
  </a>
);

/** Must not stand in a link or a button. `isPlain` is for a place that does something else when it is pressed. */
export function Linked({ text, isPlain = false }: { text: string; isPlain?: boolean }) {
  return withLinks(text, useContext(Context)).map((part, at) =>
    // The parts of a text have no other name.
    typeof part === "string" ? part : isPlain ? part.name : <LinkTo key={`${at}:${part.url}`} link={part} />,
  );
}

/** The numbers of texts that have no links themselves. `first` comes before them. */
export function Numbers({ texts, first }: { texts: string[]; first: Link | null }) {
  const found = numbersIn(texts, useContext(Context)).filter(({ url }) => url !== first?.url);
  const links = first ? [first, ...found] : found;
  if (links.length === 0) return null;
  return (
    <p className="numbers">
      {links.map((link) => (
        <LinkTo key={link.url} link={link} />
      ))}
    </p>
  );
}
