import { useLayoutEffect, useRef } from "preact/hooks";
import type { ComponentChildren } from "preact";
import { TextAction } from "../ds/Button";

/**
 * The one window frame: top bar, activity rail, optional side panels around the work area, an optional bottom dock
 * and the status bar. Narrow layouts keep the touch order (bottom navigation first, header inside the work area)
 * and never show a right panel or a dock.
 */
export function AppFrame({ top, activity, left, main, right, dock, status, overlay, narrow = false, covered = false, live, mainClass = "pc-main", header }: {
  top?: ComponentChildren; activity?: ComponentChildren; left?: ComponentChildren; main: ComponentChildren;
  right?: ComponentChildren; dock?: ComponentChildren; status?: ComponentChildren; narrow?: boolean;
  /** The overlay fills the content area (the assistant's full view): the side panels are hidden, not unmounted, so the page keeps their state. */
  covered?: boolean;
  /** Floats over the work area, above the dock and status bar, such as the assistant sheet. */
  overlay?: ComponentChildren;
  /** Polite announcements above the main landmark, such as a lost connection. */
  live?: ComponentChildren; mainClass?: string;
  /** Receives the static page-head region a screen fills through `FrameSlot name="header"`, first inside `main`. */
  header?: (element: HTMLDivElement | null) => void;
}) {
  const docked = !narrow && !!dock;
  const frame = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    const root = frame.current;
    if (!root) return;
    let dock: HTMLElement | null = null, sessionHeader: HTMLElement | null = null, topBar: HTMLElement | null = null;
    const measureDock = () => {
      root.style.setProperty("--pc-dock-height", `${dock?.getBoundingClientRect().height ?? 0}px`);
      root.style.setProperty("--pc-frame-header-height", `${topBar?.getBoundingClientRect().height ?? 0}px`);
      const body = root.querySelector(".pc-body");
      root.style.setProperty("--pc-assistant-header-height", `${sessionHeader && body ? Math.max(0, sessionHeader.getBoundingClientRect().bottom - body.getBoundingClientRect().top) : 0}px`);
    };
    const observer = new ResizeObserver(measureDock);
    const observeDock = () => {
      const nextTopBar = root.querySelector<HTMLElement>(".pc-topbar");
      if (nextTopBar !== topBar) {
        if (topBar) observer.unobserve(topBar);
        topBar = nextTopBar;
        if (topBar) observer.observe(topBar);
      }
      const next = root.querySelector<HTMLElement>(".pc-work-wrap > .pc-dock > .pc-offline-controls > .pc-dock__panel");
      if (next !== dock) {
        if (dock) observer.unobserve(dock);
        dock = next;
        if (dock) observer.observe(dock);
      }
      // The first header that is drawn: the shell's page-head slot is display:none while it is empty.
      const nextHeader = Array.from(root.querySelectorAll<HTMLElement>(".pc-session-bar, .pc-page-head, .pc-main-scroll .pc-page > header, .pc-main-scroll .pc-page-header")).find(el => el.getClientRects().length > 0) ?? null;
      if (nextHeader !== sessionHeader) {
        if (sessionHeader) observer.unobserve(sessionHeader);
        sessionHeader = nextHeader;
        if (sessionHeader) observer.observe(sessionHeader);
      }
      measureDock();
    };
    observeDock();
    const children = new MutationObserver(observeDock);
    children.observe(root, { childList: true, subtree: true });
    return () => { children.disconnect(); observer.disconnect(); };
  }, [docked]);
  // Page head lives inside `main` so Skip to content and the landmark include the title; only `.pc-main-scroll` scrolls.
  const work = <div className="pc-work">
    {narrow && top}
    {narrow && <div aria-live="polite" role="status" className="pc-live-region">{live}</div>}
    <main id="main-content" tabIndex={-1} className={mainClass}>
      <div ref={header} className="pc-page-head" />
      <div className="pc-main-scroll"><div className="pc-offline-controls">{main}</div></div>
    </main>
  </div>;
  return <div ref={frame} className={`pc-app${narrow ? " pc-app--narrow" : ""}${status ? " pc-app--with-status" : ""}${docked ? " pc-app--with-dock" : ""}${live ? " pc-app--offline" : ""}${covered ? " pc-app--covered" : ""}`}>
    <TextAction href="#main-content" className="skip-link" onClick={event => { event.preventDefault(); document.getElementById("main-content")?.focus(); }}>Skip to content</TextAction>
    {!narrow && top}
    {!narrow && <div aria-live="polite" role="status" className="pc-live-region">{live}</div>}
    {narrow && activity}
    <div className="pc-body">
      {!narrow && activity}
      {left}
      {<div className="pc-work-wrap">{work}{docked && <div className="pc-dock"><div className="pc-offline-controls">{dock}</div></div>}{overlay && <div className="pc-offline-controls">{overlay}</div>}</div>}
      {!narrow && right}
    </div>
    {status}
  </div>;
}
