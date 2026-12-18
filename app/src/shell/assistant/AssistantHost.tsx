import { useEffect } from "preact/hooks";
import { AuroraLauncher, AuroraSheet } from "../../ds/AuroraSheet";
import { DensityContext } from "../../ds/Density";
import type { Route } from "../../router";
import { assistantView } from "../assistant-entry";
import { ChatsMenu } from "./ChatsMenu";
import { ChatMessages, suggestions } from "./ChatMessages";
import { Composer } from "./Composer";
import { useAssistant } from "./engine";
import { ChatPanel, DetailsPanel, FullTitle, PanelToggle, SizeControls, useFocusAcrossPanels, usePanels } from "./FullView";

const isMac = () => typeof navigator !== "undefined" && /Mac/i.test(navigator.platform);

/**
 * The assistant: one engine and one sheet over every page. Expanded, on a wide screen, the sheet is the full view
 * (AssistantFull board): it fills the content area, with the chats and the chat's details as panels on the aurora.
 * `#/assistant` opens it that way.
 */
export default function AssistantHost({ route, narrow, repo, repoLabel, onNewTask }: {
  route: Route; narrow: boolean; repo: string | null; repoLabel: string | null; onNewTask: () => void;
}) {
  const assistant = useAssistant({ route, repo, repoLabel, onNewTask, narrow });
  const { layer, open, onPage, setup, available, preferences, full, toggle } = assistant;
  const panels = usePanels(assistant);
  useFocusAcrossPanels(assistant, panels);
  // The shell hides the page's side panels and lends its panel toggles while the full view is up, and ⌘W leaves it.
  useEffect(() => { assistantView.setFull(full); }, [full]);
  useEffect(() => () => assistantView.setFull(false), []);
  useEffect(() => assistantView.onClose(() => { if (!assistant.full) return false; assistant.collapse(); assistant.focusEntry(); return true; }), [assistant.full, assistant.collapse]);
  if (!assistant.api) return null;
  // The chats: their panel in the full view while it shows, else the menu on the chat's title.
  const lead = <>
    {panels.room && <PanelToggle assistant={assistant} side="chats" />}
    {!panels.chats && <ChatsMenu assistant={assistant} placement="below" label={full ? "Chats" : undefined} />}
  </>;
  return <DensityContext.Provider value={narrow ? "touch" : "compact"}><div ref={layer} data-setup={setup ? "true" : "false"} data-available={available ? "true" : "false"} data-still={preferences.stillAurora ? "true" : "false"} className={narrow ? "pc-aurora-layer pc-aurora-layer--narrow" : "pc-aurora-layer"}><div className="pc-assistant-positioner">
    <AuroraSheet label="Assistant" autoScroll={available} followKey={assistant.sent} open={open} generating={!!assistant.pending} narrow={narrow} expanded={assistant.hasCard} maximized={full}
      onClose={assistant.close} onEscape={assistant.escape}
      restoreFocus={() => layer.current?.querySelector<HTMLElement>(".pc-aurora-launcher")}
      covers={() => layer.current?.closest(".pc-work-wrap")?.querySelector<HTMLElement>(":scope > .pc-work")}
      lead={!setup && lead}
      title={<FullTitle assistant={assistant} />}
      // The launcher hides while the sheet is open, so the sheet carries its own close control.
      header={<>{panels.room && <PanelToggle assistant={assistant} side="details" />}<SizeControls assistant={assistant} narrow={narrow} /></>}
      start={panels.chats && <ChatPanel assistant={assistant} />}
      end={panels.details && <DetailsPanel assistant={assistant} />}
      messages={<ChatMessages assistant={assistant} />}
      suggestions={suggestions(assistant)}
      composer={<Composer assistant={assistant} />} />
    <div className="sr-only" role="status" aria-live="polite" aria-atomic="true" data-assistant-announcer>{assistant.announcement}</div>
    {preferences.showButton && !open && !onPage && <AuroraLauncher open={false} onClick={() => toggle()} shortcut={!narrow ? isMac() ? "⌘J" : "Ctrl J" : undefined} />}
  </div></div>
  </DensityContext.Provider>;
}
