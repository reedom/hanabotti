/** How many can go out at once, and how large each may be. `src/pictures.rs` and `src/documents.rs` have the same numbers. */
export const MAX_COUNT = 5;
export const MAX_BYTES = 5 * 1024 * 1024;

/** A picture that the user has pasted and not sent. `draft` is the key of the text that it stands with. */
export type Picture = { id: string; draft: string; at: number; bytes: ArrayBuffer };

const PNG = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
const JPEG = [0xff, 0xd8, 0xff];

/** The content decides, because a type can say anything. */
export function isPicture(bytes: ArrayBuffer): boolean {
  const start = new Uint8Array(bytes, 0, Math.min(bytes.byteLength, PNG.length));
  return [PNG, JPEG].some((magic) => magic.every((byte, at) => start[at] === byte));
}

/** Which of the pasted pictures fit next to `count` others, and why the rest does not. */
export function fitting(pasted: ArrayBuffer[], count: number): { taken: ArrayBuffer[]; reason: string | null } {
  const fine = pasted.filter((bytes) => bytes.byteLength <= MAX_BYTES && isPicture(bytes));
  const taken = fine.slice(0, Math.max(MAX_COUNT - count, 0));
  if (taken.length === pasted.length) return { taken, reason: null };
  if (pasted.some((bytes) => !isPicture(bytes))) return { taken, reason: "付けられる画像は PNG と JPEG だけ" };
  if (fine.length < pasted.length) return { taken, reason: "5 MB を超える画像は付けられない" };
  return { taken, reason: `画像は一度に ${MAX_COUNT} 枚まで` };
}

/** The pictures on the clipboard. None when it has text as well, which is what the user means then. */
export function picturesOn(clipboard: Pick<DataTransfer, "getData" | "files">): File[] {
  if (clipboard.getData("text/plain") !== "") return [];
  return [...clipboard.files].filter(({ type }) => type.startsWith("image/"));
}

/** In the Base64 for URLs, because the app writes each slash of the common one as two letters. */
export function encode({ bytes }: Picture): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(String(reader.result).split(",")[1]?.replaceAll("+", "-").replaceAll("/", "_") ?? "");
    reader.onerror = () => reject(reader.error);
    reader.readAsDataURL(new Blob([bytes]));
  });
}

/** Where the number of the pictures is kept. What the page asks at once cannot wait for the database. */
export const countKey = (draft: string) => `${draft}:pictures`;

export function countOf(draft: string, read: (key: string) => string | null = (key) => localStorage.getItem(key)): number {
  return Number(read(countKey(draft)) ?? 0);
}

export type InstructionDraft = {
  text: string;
  id: string;
  /** The pictures that `id` was made for. */
  pictures?: string[];
  /** What the words are about, which `id` was made for as well. */
  subject?: string;
};

/** The service takes each number once. So the same words and pictures about the same keep it when they go out again, and others get a new one. */
export function numbered(draft: InstructionDraft, pictures: string[], subject = ""): InstructionDraft {
  const isSame = draft.id !== "" && pictures.join() === (draft.pictures ?? []).join() && subject === (draft.subject ?? "");
  return isSame ? draft : { ...draft, id: crypto.randomUUID(), pictures, ...(subject && { subject }) };
}

const STORE = "pictures";
const BY_DRAFT = "draft";

const done = <T,>(request: IDBRequest<T>) =>
  new Promise<T>((resolve, reject) => {
    request.onsuccess = () => resolve(request.result);
    request.onerror = () => reject(request.error);
  });

let opening: Promise<IDBDatabase> | null = null;

function database(): Promise<IDBDatabase> {
  opening ??= (async () => {
    const request = indexedDB.open("hanabotti", 1);
    request.onupgradeneeded = () => request.result.createObjectStore(STORE, { keyPath: "id" }).createIndex(BY_DRAFT, "draft");
    const opened = await done(request);
    opened.onclose = () => (opening = null);
    return opened;
  })().catch((error: unknown) => {
    opening = null;
    throw error;
  });
  return opening;
}

/** Everything that `work` does is stored, or nothing. */
async function inStore<T>(mode: IDBTransactionMode, work: (store: IDBObjectStore) => Promise<T>): Promise<T> {
  const transaction = (await database()).transaction(STORE, mode);
  const end = new Promise<void>((resolve, reject) => {
    transaction.oncomplete = () => resolve();
    transaction.onabort = () => reject(transaction.error);
  });
  const [result] = await Promise.all([work(transaction.objectStore(STORE)), end]);
  return result;
}

async function listed(store: IDBObjectStore, draft: string): Promise<Picture[]> {
  const pictures = (await done(store.index(BY_DRAFT).getAll(draft))) as Picture[];
  return pictures.sort((one, other) => one.at - other.at);
}

function count(draft: string, pictures: Picture[]): Picture[] {
  if (pictures.length > 0) localStorage.setItem(countKey(draft), String(pictures.length));
  else localStorage.removeItem(countKey(draft));
  return pictures;
}

export const load = async (draft: string) => count(draft, await inStore("readonly", (store) => listed(store, draft)));

/** Another tab may have added some to the same draft, so the store decides how many still fit. */
export async function add(draft: string, pasted: ArrayBuffer[]): Promise<{ pictures: Picture[]; reason: string | null }> {
  const stored = await inStore("readwrite", async (store) => {
    const old = await listed(store, draft);
    const { taken, reason } = fitting(pasted, old.length);
    const last = old.at(-1)?.at ?? 0;
    const added = taken.map((bytes, index): Picture => ({ id: crypto.randomUUID(), draft, at: last + index + 1, bytes }));
    for (const picture of added) store.add(picture);
    return { pictures: [...old, ...added], reason };
  });
  count(draft, stored.pictures);
  return stored;
}

export async function remove(draft: string, ids: string[]): Promise<Picture[]> {
  const left = await inStore("readwrite", async (store) => {
    for (const id of ids) store.delete(id);
    return listed(store, draft);
  });
  return count(draft, left);
}

/** Drops the pictures of all drafts whose key `isOver` names. */
export async function forget(isOver: (draft: string) => boolean): Promise<void> {
  await inStore("readwrite", async (store) => {
    const drafts = store.index(BY_DRAFT);
    const pictures = await done(store.getAllKeys());
    if (pictures.length === 0) return;
    await new Promise<void>((resolve, reject) => {
      const request = drafts.openKeyCursor();
      request.onerror = () => reject(request.error);
      request.onsuccess = () => {
        const cursor = request.result;
        if (!cursor) return resolve();
        if (isOver(String(cursor.key))) store.delete(cursor.primaryKey);
        cursor.continue();
      };
    });
  });
}
