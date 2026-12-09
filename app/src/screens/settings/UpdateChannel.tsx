import { channelCatchUpNote, NIGHTLY_CHANNEL_WARNING } from "../../../../src/view-model/updates";
import type { ConfigData } from "../../model/strategy";
import { SegmentedControl } from "../../ds/Patterns";
import { SettingRow } from "../../ds/SettingRow";
import { useTaskContext } from "../task-shared";
import { ImmediateSetting } from "./ImmediateSetting";
import { ResourceState, useResource } from "./shared";

/** Stable or nightly releases for this desktop. A successful change asks for a check on the new channel. */
export function UpdateChannel({ installed, initialData, disabled, disabledReason, onSaved }: { installed: string; initialData?: ConfigData; disabled: boolean; disabledReason?: string; onSaved: () => void }) {
  const { state } = useTaskContext();
  const config = useResource<ConfigData>("config.get", {}, initialData);
  const channel = config.data?.keys.update_channel?.value === "nightly" ? "nightly" : "stable";
  const note = config.data ? channelCatchUpNote(installed, channel) : null;
  return <><SettingRow variant="board" label="Update channel" description={[channel === "nightly" && NIGHTLY_CHANNEL_WARNING, disabledReason].filter(Boolean).join(" ") || undefined}><ImmediateSetting value={channel} operation={value => ({op:"config.set",params:{key:"update_channel",value}})} onSaved={() => { config.reload(); onSaved(); }}>{(value, change, saving) => <SegmentedControl variant="board" label="Update channel" value={value} disabled={!config.data||disabled||saving||!state.connected} options={[{value:"stable",label:"Stable"},{value:"nightly",label:"Nightly"}]} onChange={next => change(next === "nightly" ? "nightly" : "stable")}/>}</ImmediateSetting></SettingRow>{note && <p className="u3-muted">{note}</p>}<ResourceState resource={config}><span/></ResourceState></>;
}
