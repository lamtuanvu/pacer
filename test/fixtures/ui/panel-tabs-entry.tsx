import { render } from "preact";
import { PanelTabs } from "../../../app/src/ds/PanelTabs";

const tabs = [{ id: "boards", label: "Boards", badge: 2 }, { id: "findings", label: "Findings", badge: 17 }, { id: "system", label: "System" }, { id: "revisions", label: "Revisions" }, { id: "comments", label: "Comments", badge: 3 }];
(window as unknown as { show(width: number, value: string): void }).show = (width, value) => {
  const root = document.getElementById("root")!;
  root.style.width = `${width}px`;
  render(<PanelTabs id="t" label="Panel" compact tabs={tabs} value={value} onChange={() => {}} />, root);
};
