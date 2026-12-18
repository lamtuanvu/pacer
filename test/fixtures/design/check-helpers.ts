import { checkBoard, type CheckContext, type Finding, type Report, type ReportElement } from "../../../plugins/pacer-design/checks";
import { starterTokens } from "../../../plugins/pacer-design/system/rules";

export const tokens = starterTokens();
export const board = (name: string) => new URL(`./boards/${name}`, import.meta.url);
export const read = async (name: string) => await Bun.file(board(name)).text();

export const el = (over: Partial<ReportElement> = {}): ReportElement => ({
  selector: "html > body > p", tag: "p", rect: { x: 0, y: 0, w: 200, h: 24 }, text: "", color: "rgb(24, 24, 27)", background: "rgba(0, 0, 0, 0)",
  fontFamily: 'system-ui, -apple-system, "Segoe UI", sans-serif', fontSize: 14, fontWeight: 400, lineHeight: 20, radius: [0, 0, 0, 0], padding: [0, 0, 0, 0], gap: null,
  overflowX: false, overflowY: false, clipped: false, role: null, name: null, focusable: false, href: null, ...over,
});
export const report = (elements: ReportElement[], over: Partial<Report> = {}): Report => ({ v: 1, board: "a", hash: "h", viewport: { w: 1440, h: 900 }, theme: "light", truncated: false, elements, ...over });
export const run = (html: string, rep: Report | null, ctx: CheckContext = {}, system = tokens): Finding[] => checkBoard(html, system, rep, ctx);
export const only = (findings: Finding[], rule: string) => findings.filter(f => f.rule === rule);
export const PAGE = "<!doctype html><html><head><title>t</title></head><body><p>hello</p></body></html>";
