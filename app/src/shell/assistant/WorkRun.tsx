import { useState } from "preact/hooks";
import type { ToolItem } from "../../../../src/assistant/journal";
import { Button } from "../../ds/Button";
import { Icon } from "../../ds/icons";
import { useUniqueId } from "../../ds/useUniqueId";
import { ToolLine } from "./ToolLine";
import { toolTime, workSummary } from "./model";

/** A turn's tool calls: open while the turn is live, folded to one line once it ends. The reader's own choice wins. */
export function WorkRun({ tools, running, turnLive }: { tools: ToolItem[]; running: boolean; turnLive: boolean }) {
  const [pick, setPick] = useState<boolean | null>(null);
  const id = useUniqueId();
  const open = pick ?? turnLive;
  const settled = tools.filter(t => t.state !== "running").length;
  const label = running ? `Reading pacer · ${settled} of ${tools.length} · ${toolTime(tools.reduce((n, t) => n + (t.ms ?? 0), 0))}` : workSummary(tools);
  return <div className="pc-assistant-run" data-live={running ? "true" : "false"}>
    <Button variant="quiet" size="xs" className="pc-assistant-run__toggle" aria-expanded={open} aria-controls={open ? id : undefined} onClick={() => setPick(!open)}>
      <span className="pc-assistant-run__chevron"><Icon name="chevron-right" /></span>
      {running && <span className="pc-assistant-run__spinner" aria-hidden="true" />}
      <span>{label}</span>
    </Button>
    {open && <ul id={id} className="pc-assistant-run__lines">{tools.map(tool => <ToolLine key={tool.id} tool={tool} />)}</ul>}
  </div>;
}
