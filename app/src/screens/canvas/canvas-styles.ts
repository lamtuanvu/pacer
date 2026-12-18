/** The canvas screen's stylesheet, adopted once per document; the run strip and the canvas link use it on the run view too. */
import { useEffect } from "preact/hooks";
import styles from "./canvas.css" with { type: "text" };

const styledDocuments = new WeakSet<Document>();
export function useCanvasStyles() {
  useEffect(() => {
    if (styledDocuments.has(document)) return;
    const sheet = new CSSStyleSheet();
    sheet.replaceSync(styles);
    document.adoptedStyleSheets = [...document.adoptedStyleSheets, sheet];
    styledDocuments.add(document);
  }, []);
}

