import { render } from "preact";
import { PanelTabs } from "../../../app/src/ds/PanelTabs";

const tabs = [{ id: "boards", label: "Boards", badge: 2 }, { id: "findings", label: "Findings", badge: 17 }, { id: "system", label: "System" }, { id: "revisions", label: "Revisions" }, { id: "comments", label: "Comments", badge: 3 }];
(window as unknown as { show(width: number, value: string): void }).show = (width, value) => {
  const root = document.getElementById("root")!;
  root.style.width = `${width}px`;
  render(<PanelTabs id="t" label="Panel" compact tabs={tabs} value={value} onChange={() => {}} />, root);
};

// The canvas panel's strip (Build present): the board's order, dropping tabs by `keep`.
const canvasTabs = [{ id: "boards", label: "Boards", keep: 0, badge: 2 }, { id: "findings", label: "Findings", keep: 1, badge: 17 }, { id: "system", label: "System", keep: 2 },
  { id: "build", label: "Build", keep: 4 }, { id: "revisions", label: "Revisions", keep: 3 }, { id: "comments", label: "Comments", keep: 5, badge: 3 }];
(window as unknown as { showCanvas(width: number, value: string): void }).showCanvas = (width, value) => {
  const root = document.getElementById("root")!;
  root.style.width = `${width}px`;
  render(<PanelTabs id="c" label="Canvas panel" tabs={canvasTabs} value={value} onChange={() => {}} maxVisible={5} compact />, root);
};
