import type { ToolItem } from "../../../../src/assistant/journal";
import { Icon, type IconName } from "../../ds/icons";
import { useUniqueId } from "../../ds/useUniqueId";
import { useState } from "preact/hooks";
import { Button } from "../../ds/Button";
import { toolTime } from "./model";

const ICONS: Record<ToolItem["category"], IconName> = { read: "files", usage: "gauge", route: "routing", activity: "activity-runs", proposal: "bolt", other: "spark" };

/** One tool call: the host's verb and target, its state in words, and its result when it has one. */
export function ToolLine({ tool }: { tool: ToolItem }) {
  const [open, setOpen] = useState(false);
  const id = useUniqueId();
  const state = tool.state === "running" ? "Running" : tool.state === "failed" ? "Failed" : tool.ms != null ? toolTime(tool.ms) : "";
  const head = <>
    <span className="pc-assistant-tool__icon"><Icon name={ICONS[tool.category] ?? "spark"} /></span>
    <span className="pc-assistant-tool__text"><strong>{tool.verb}</strong> {tool.target}</span>
    <span className="pc-assistant-tool__state" data-state={tool.state}>{state}</span>
  </>;
  // A line with no result has nothing to open (UI-13).
  if (!tool.output) return <li className="pc-assistant-tool"><div className="pc-assistant-tool__head">{head}</div></li>;
  return <li className="pc-assistant-tool">
    <Button variant="quiet" size="xs" className="pc-assistant-tool__head" aria-expanded={open} aria-controls={open ? id : undefined} onClick={() => setOpen(o => !o)}>{head}</Button>
    {open && <div id={id} className="pc-assistant-tool__result">
      <pre>{tool.output}</pre>
      {tool.truncated && <p>Showing the first 2 KB</p>}
    </div>}
  </li>;
}
