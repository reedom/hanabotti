/** Runs in the page of an agent, before its own scripts. It only tells the page around it what the user asks about. */
import { drawIn, elementsIn, watchAreaKeys, watchAreas, wordsIn } from "./area";
import { type Box, cut, type Found, newsOf, overlap } from "./quotes";
import { pickIn, watchSelection } from "./selection";

if (window.parent !== window) {
  // Only pages of the service may show this one, and it does not know its own origin.
  const send = (found: Found) => window.parent.postMessage(newsOf(found), "*");
  /** Shows what the user asks about, from when the page around takes it until that is over. Nobody can ask in some pages. */
  let line: HTMLElement | null = null;
  let area: Box | null = null;
  const forget = () => {
    line?.remove();
    line = null;
    area = null;
  };
  const show = () => {
    if (!area) return;
    line ??= document.createElement("div");
    drawIn(line, "absolute", area);
    document.documentElement.append(line);
  };

  watchSelection(document, () => {
    const found = pickIn(document.documentElement);
    if (!found) return;
    forget();
    send(found);
  });
  watchAreaKeys(document);

  const begin = () => {
    forget();
    // The page opens its panel only while the focus is here, and a press that draws does not bring it.
    window.focus();
    return document.body;
  };
  watchAreas(document, begin, (body, drawn) => {
    // The mouse may go on outside.
    const box = overlap(drawn, { left: 0, top: 0, right: innerWidth, bottom: innerHeight });
    const picked = { ...cut(wordsIn(body, box), "", ""), elements: elementsIn(body, box) };
    if (picked.text === "" && !picked.elements) return;
    area = { left: box.left + scrollX, right: box.right + scrollX, top: box.top + scrollY, bottom: box.bottom + scrollY };
    send({ picked, edges: box });
  });
  addEventListener("message", ({ source, data }) => {
    if (source !== window.parent) return;
    if (data?.hanabotti === "shown") show();
    if (data?.hanabotti === "done") forget();
  });
}
