import type { DocumentRef } from "./generated/DocumentRef";

const body = (id: number) => `/documents/${id}/body`;

/** The page of an agent. It can run scripts, but it reaches neither this page nor the network. */
export function Sheet({ document, isLarge = false }: { document: DocumentRef; isLarge?: boolean }) {
  if (document.is_purged) return <p className="muted">案件を終えるか削除してから 14 日たったので、図の中身を消した</p>;
  if (document.media !== "html") return <img src={body(document.id)} alt={document.title} data-document={document.id} data-media={document.media} />;
  return <iframe className={isLarge ? "large" : undefined} src={body(document.id)} title={document.title} data-document={document.id} sandbox="allow-scripts" />;
}

export function Documents({ documents, without }: { documents: DocumentRef[]; without?: number }) {
  return documents
    .filter(({ id }) => id !== without)
    .map((document) => (
      <figure key={document.id} className="document">
        <figcaption>
          <b>{document.title}</b>
          {!document.is_purged && (
            <a href={`/documents/${document.id}`} target="_blank" rel="noreferrer">
              別のタブで開く
            </a>
          )}
        </figcaption>
        <Sheet document={document} />
      </figure>
    ));
}
