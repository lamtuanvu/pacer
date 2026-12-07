import { assistantPage } from "../../shell/assistant-entry";
import { useTaskContext } from "../task-shared";

/** The `#/assistant` route: only a place. The assistant's lazy host draws the full view here, so it shares the sheet's engine. */
export function AssistantSlot() {
  const ops = useTaskContext()?.state.features.ops;
  return ops?.size && !ops.has("assistant.status") ? <p role="status">Update pacer to use the assistant.</p> : <div className="pc-assistant-slot" ref={assistantPage.mount} />;
}
