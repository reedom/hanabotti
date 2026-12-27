import type { ReactNode } from "react";
import { Linked } from "./Linked";
import { StopAll } from "./StopAll";

/** Stays at the top while the page scrolls. `face` comes before the name, and the children after it. `name` is cut off when it is long, and shows in full under the pointer. */
export function Bar({ href, back, face, name, children }: { href?: string; back?: ReactNode; face?: ReactNode; name: string; children?: ReactNode }) {
  return (
    <header className="bar">
      {href && <a href={href}>{back}</a>}
      {face}
      <h1 title={name}><Linked text={name} /></h1>
      {children}
      <a className="search" href="/search" aria-current={location.pathname === "/search" ? "page" : undefined} title="すべての案件から探す（/ キー）">探す</a>
      <StopAll />
    </header>
  );
}

/** The part of a label that a narrow window leaves out. Screen readers still get it. */
export function Extra({ children }: { children: string }) {
  return <span className="extra">{children}</span>;
}
