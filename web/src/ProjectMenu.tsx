import { Fragment, type MouseEvent, useSyncExternalStore } from "react";
import type { Entry, Page } from "./pages";

/** The browser tells only about steps back and forward. */
const MOVED = "hanabotti:moved";

const follow = (listener: () => void) => {
  for (const name of ["popstate", MOVED]) addEventListener(name, listener);
  return () => {
    for (const name of ["popstate", MOVED]) removeEventListener(name, listener);
  };
};

export const useSearch = () => useSyncExternalStore(follow, () => location.search);

/** Without loading the page again, so that the questions beside it stay as they are. */
export function goTo(search: string) {
  history.pushState(null, "", location.pathname + search);
  dispatchEvent(new Event(MOVED));
}

export function ProjectMenu({ menu, current }: { menu: Entry[]; current: Page }) {
  const go = (event: MouseEvent<HTMLAnchorElement>, page: Page) => {
    if (event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
    event.preventDefault();
    if (page === current) return;
    goTo(`?page=${page}`);
    scrollTo(0, 0);
  };
  const firstRecord = menu.find(({ isRecord }) => isRecord)?.page;
  return (
    <nav className="menu" aria-label="この案件の内容">
      {menu.map(({ page, name, count, mine }) => (
        <Fragment key={page}>
          {page === firstRecord && <hr />}
          <a href={`?page=${page}`} aria-current={page === current ? "page" : undefined} onClick={(event) => go(event, page)}>
            <span>{name}</span>
            {mine > 0 ? <span className="turn">あなたの番 {mine}</span> : <span className="count">{count}</span>}
          </a>
        </Fragment>
      ))}
    </nav>
  );
}
