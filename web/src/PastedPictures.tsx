import { type ClipboardEvent, type ComponentProps, type ReactNode, useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import type { DocumentRef } from "./generated/DocumentRef";
import { add, countKey, countOf, fitting, load, type Picture, picturesOn, remove } from "./pictures";

/** Fails for a file that only begins like a picture. */
const decode = ({ bytes }: Pick<Picture, "bytes">) => createImageBitmap(new Blob([bytes]));

async function areReadable(pasted: ArrayBuffer[]): Promise<boolean> {
  try {
    for (const bytes of pasted) (await decode({ bytes })).close();
    return true;
  } catch {
    return false;
  }
}

export type Pasted = {
  pictures: Picture[];
  /** Some are still being read or stored, so nothing may go out without them. */
  isBusy: boolean;
  reason: string | null;
  paste: (event: ClipboardEvent) => void;
  drop: (ids: string[]) => Promise<void>;
};

/** The pictures next to a text. `draft` is the key where the text is kept. */
export function usePictures(draft: string): Pasted {
  const [pictures, setPictures] = useState<Picture[]>([]);
  // The first one reads what is there. Without any, the user does not have to wait.
  const [running, setRunning] = useState(() => (countOf(draft) > 0 ? 1 : 0));
  const [reason, setReason] = useState<string | null>(null);
  useEffect(() => {
    const read = () =>
      load(draft)
        .then(setPictures)
        .catch(() => countOf(draft) > 0 && setReason("書きかけの画像を読めなかった"));
    read().finally(() => setRunning((running) => Math.max(running - 1, 0)));
    // Another tab may show the same field.
    const follow = (event: StorageEvent) => {
      if (event.key === countKey(draft)) read();
    };
    addEventListener("storage", follow);
    return () => removeEventListener("storage", follow);
  }, [draft]);

  const store = async (files: File[]) => {
    setRunning((running) => running + 1);
    setReason(null);
    try {
      const pasted = await Promise.all(files.map((file) => file.arrayBuffer()));
      // Only those that may be stored are worth reading.
      const readable = await areReadable(fitting(pasted, 0).taken);
      const stored = readable ? await add(draft, pasted) : { pictures: null, reason: "読めない画像なので、付けられない" };
      if (stored.pictures) setPictures(stored.pictures);
      setReason(stored.reason);
    } catch {
      setReason("画像を付けられなかった");
    }
    setRunning((running) => running - 1);
  };
  return {
    pictures,
    isBusy: running > 0,
    reason,
    paste: (event) => {
      const files = picturesOn(event.clipboardData);
      if (files.length === 0) return;
      event.preventDefault();
      void store(files);
    },
    drop: async (ids) => {
      setReason(null);
      try {
        setPictures(await remove(draft, ids));
      } catch {
        // They must not go out again with the next text.
        setPictures((pictures) => pictures.filter(({ id }) => !ids.includes(id)));
        setReason("画像を消せなかった。画面を読み込み直すと、また出る");
      }
    },
  };
}

function Drawn({ picture, size }: { picture: Picture; size?: number }) {
  const canvas = useRef<HTMLCanvasElement>(null);
  useEffect(() => {
    let isGone = false;
    // The page may show no picture from memory, but it may draw one.
    decode(picture)
      .then((image) => {
        if (!isGone && canvas.current) {
          const scale = size === undefined ? 1 : Math.min((size * devicePixelRatio) / Math.max(image.width, image.height), 1);
          canvas.current.width = Math.max(Math.round(image.width * scale), 1);
          canvas.current.height = Math.max(Math.round(image.height * scale), 1);
          canvas.current.getContext("2d")?.drawImage(image, 0, 0, canvas.current.width, canvas.current.height);
        }
        image.close();
      })
      .catch(() => undefined);
    return () => {
      isGone = true;
    };
  }, [picture, size]);
  return <canvas ref={canvas} />;
}

function Enlarged({ name, children, onClose }: { name: string; children: ReactNode; onClose: () => void }) {
  const dialog = useRef<HTMLDialogElement>(null);
  useEffect(() => dialog.current?.showModal(), []);
  return createPortal(
    <dialog ref={dialog} className="enlarged" aria-label={name} onClose={onClose} onClick={() => dialog.current?.close()}>
      <button type="button">閉じる</button>
      {children}
    </dialog>,
    document.body,
  );
}

const SMALL = 72;

/** What goes out with the text above it. */
export function PastedPictures({ pasted: { pictures, isBusy, reason, drop }, isLocked = false }: { pasted: Pasted; isLocked?: boolean }) {
  const [shown, setShown] = useState<Picture | null>(null);
  return (
    <>
      {pictures.length > 0 && (
        <ul className="pasted" aria-label="付けた画像">
          {pictures.map((picture, index) => (
            <li key={picture.id}>
              <button type="button" className="thumb" aria-label={`画像 ${index + 1} を大きく見る`} onClick={() => setShown(picture)}>
                <Drawn picture={picture} size={SMALL} />
              </button>
              <button type="button" className="plain" disabled={isLocked || isBusy} aria-label={`画像 ${index + 1} を外す`} onClick={() => drop([picture.id])}>
                外す
              </button>
            </li>
          ))}
        </ul>
      )}
      {reason && !isLocked && (
        <p className="warning" role="alert">
          {reason}
        </p>
      )}
      {shown && (
        <Enlarged name="付けた画像" onClose={() => setShown(null)}>
          <Drawn picture={shown} />
        </Enlarged>
      )}
    </>
  );
}

/** What the user sent with an answer or an instruction. */
export function SentPictures({ documents }: { documents: DocumentRef[] }) {
  const [shown, setShown] = useState<DocumentRef | null>(null);
  if (documents.length === 0) return null;
  if (documents.every((document) => document.is_purged)) return <p className="muted">画像 {documents.length} 枚は、案件を終えるか削除してから 14 日たったので消した</p>;
  return (
    <>
      <ul className="pasted" aria-label="送った画像">
        {documents.map((document) => (
          <li key={document.id}>
            <button type="button" className="thumb" aria-label={`${document.title} を大きく見る`} onClick={() => setShown(document)}>
              <img src={`/documents/${document.id}/body`} alt="" />
            </button>
          </li>
        ))}
      </ul>
      {shown && (
        <Enlarged name={shown.title} onClose={() => setShown(null)}>
          <img src={`/documents/${shown.id}/body`} alt={shown.title} />
        </Enlarged>
      )}
    </>
  );
}

/** A field whose text goes where no picture can follow. */
export function PlainArea({ onChange, ...props }: ComponentProps<"textarea">) {
  const [isRefused, setIsRefused] = useState(false);
  return (
    <>
      <textarea
        {...props}
        onChange={(event) => {
          setIsRefused(false);
          onChange?.(event);
        }}
        onPaste={(event) => {
          const hasPicture = picturesOn(event.clipboardData).length > 0;
          setIsRefused(hasPicture);
          if (hasPicture) event.preventDefault();
        }}
      />
      {isRefused && (
        <p className="warning" role="alert">
          この欄には画像を付けられない
        </p>
      )}
    </>
  );
}
