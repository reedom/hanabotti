import { expect, test, vi } from "vitest";
import { takesEscape, watchDialogs } from "./escape";

const pressOf = (changes: object = {}) => ({ key: "Escape", keyCode: 27, isComposing: false, repeat: false, preventDefault: vi.fn(), stopPropagation: vi.fn(), ...changes });

test("Esc を受け取ったら、macOS に渡さない", () => {
  const press = pressOf();
  expect(takesEscape(press)).toBe(true);
  expect(press.preventDefault).toHaveBeenCalledOnce();
});

test.each([{ key: "a", keyCode: 65 }, { isComposing: true }, { keyCode: 229 }])("ほかのキーと変換中の Esc には触らない %#", (changes) => {
  const press = pressOf(changes);
  expect(takesEscape(press)).toBe(false);
  expect(press.preventDefault).not.toHaveBeenCalled();
});

function pageWith(dialogs: { close: () => void }[]) {
  let listener: (event: unknown) => void = () => undefined;
  const page = { querySelectorAll: () => dialogs, addEventListener: (_: string, act: typeof listener) => (listener = act), removeEventListener: vi.fn() };
  watchDialogs(page as unknown as Document);
  return (event: unknown) => listener(event);
}

test("前にある dialog だけを閉じ、下のものには渡さない", () => {
  const [below, front, press] = [{ close: vi.fn() }, { close: vi.fn() }, pressOf()];
  pageWith([below, front])(press);
  expect(front.close).toHaveBeenCalledOnce();
  expect(below.close).not.toHaveBeenCalled();
  expect(press.preventDefault).toHaveBeenCalledOnce();
  expect(press.stopPropagation).toHaveBeenCalledOnce();
});

test("dialog が無いときの Esc は、そのまま通す", () => {
  const press = pressOf();
  pageWith([])(press);
  expect(press.preventDefault).not.toHaveBeenCalled();
  expect(press.stopPropagation).not.toHaveBeenCalled();
});

test("押し続けた Esc で、全画面まで解除しない", () => {
  const press = pressOf({ repeat: true });
  pageWith([])(press);
  expect(press.preventDefault).toHaveBeenCalledOnce();
});
