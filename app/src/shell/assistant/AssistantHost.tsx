import { useRef } from "preact/hooks";
import { createPortal } from "preact/compat";
import { AuroraLauncher, AuroraSheet } from "../../ds/AuroraSheet";
import { IconButton } from "../../ds/Button";
import { DensityContext } from "../../ds/Density";
import { Icon } from "../../ds/icons";
import { AppButtonLink } from "../../navigation";
import { hrefFor, routes, type Route } from "../../router";
import { AssistantScreen } from "../../screens/assistant/AssistantScreen";
import { ChatsMenu } from "./ChatsMenu";
import { ChatMessages, suggestions } from "./ChatMessages";
import { Composer } from "./Composer";
import { useAssistant } from "./engine";

const isMac = () => typeof navigator !== "undefined" && /Mac/i.test(navigator.platform);

/** The assistant: one engine, drawn as the sheet over every page or, on `#/assistant`, as the full view in the page itself. */
export default function AssistantHost({ route, narrow, repo, repoLabel, onNewTask }: {
  route: Route; narrow: boolean; repo: string | null; repoLabel: string | null; onNewTask: () => void;
}) {
  const assistant = useAssistant({ route, repo, repoLabel, onNewTask });
  const { layer, open, onPage, slot, setup, available, preferences, maximized, setMaximized, toggle } = assistant;
  // Where "Back to sheet" returns: the last page that was not the full view.
  const back = useRef(hrefFor(routes.dispatch(), route.query));
  // The address changes a moment before the route does.
  if (!onPage && !location.hash.startsWith("#/assistant")) back.current = location.hash || "#/";
  if (!assistant.api) return null;
  return <DensityContext.Provider value={narrow ? "touch" : "compact"}><div ref={layer} data-setup={setup ? "true" : "false"} data-available={available ? "true" : "false"} data-still={preferences.stillAurora ? "true" : "false"} className={narrow ? "pc-aurora-layer pc-aurora-layer--narrow" : "pc-aurora-layer"}><div className="pc-assistant-positioner">
    {!onPage && <AuroraSheet label="Assistant" autoScroll={available} followKey={assistant.sent} open={open} generating={!!assistant.pending} narrow={narrow} expanded={assistant.hasCard} maximized={maximized} onClose={() => toggle(false)}
      restoreFocus={() => layer.current?.querySelector<HTMLElement>(".pc-aurora-launcher")}
      covers={() => layer.current?.closest(".pc-work-wrap")?.querySelector<HTMLElement>(":scope > .pc-work")}
      // The launcher hides while the sheet is open, so the sheet carries its own close control.
      header={<>
        {!narrow && <IconButton icon={maximized ? "chevron-down" : "chevron-up"} size="sm" variant="quiet" aria-label={maximized ? "Restore assistant size" : "Expand assistant"} title={maximized ? "Restore size" : "Make the sheet taller"} onClick={() => setMaximized(m => !m)} />}
        <IconButton icon="close" size="sm" variant="quiet" aria-label="Close assistant" title={narrow ? undefined : `Close ${isMac() ? "⌘J" : "Ctrl J"}`} onClick={() => toggle(false)} />
      </>}
      messages={<ChatMessages assistant={assistant} />}
      suggestions={suggestions(assistant)}
      composer={<Composer assistant={assistant} chats={<ChatsMenu assistant={assistant} />}
        leave={<AppButtonLink size="sm" className="pc-assistant-pill" to={routes.assistant()}><Icon name="full-view" />Full view</AppButtonLink>} />} />}
    <div className="sr-only" role="status" aria-live="polite" aria-atomic="true" data-assistant-announcer>{assistant.announcement}</div>
    {preferences.showButton && !open && !onPage && <AuroraLauncher open={false} onClick={() => toggle()} shortcut={!narrow ? isMac() ? "⌘J" : "Ctrl J" : undefined} />}
  </div></div>
  {onPage && slot && createPortal(<AssistantScreen assistant={assistant} narrow={narrow} back={back.current} />, slot)}
  </DensityContext.Provider>;
}
