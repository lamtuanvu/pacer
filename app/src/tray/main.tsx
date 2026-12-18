import { DesktopConnectionShell } from "../shell/DesktopConnection";
import { startClientControl } from "../data/control";
import { render } from "preact";
import { useEffect, useState } from "preact/hooks";
import { createStore } from "../data/store";
import { confirmEffect, storeWaiter } from "../data/actions";
import { createApi } from "../data/api";
import { createTrayIpc } from "./ipc";
import { Tray } from "./Tray";
import { useTrayAppUpdate } from "./app-update";
import { attachContextMenuPolicy } from "../shell/context-menu";
import { followSavedTheme } from "../theme";

followSavedTheme();

const store = createStore(), ipc = createTrayIpc();
function TrayApp() {
  const [state, setState] = useState(store.getState);
  const [sessionEnded, setSessionEnded] = useState(false);
  const [api] = useState(() => createApi(() => setSessionEnded(true)));
  const appUpdate = useTrayAppUpdate();
  useEffect(() => {
    const unsubscribe = store.subscribe(() => setState(store.getState()));
    const stop = store.start();
    const stopControl = startClientControl(api, 'tray', async () => false);
    const detachContextMenu = attachContextMenuPolicy(window);
    return () => { stopControl(); unsubscribe(); stop(); detachContextMenu(); };
  }, []);
  return <Tray appUpdate={appUpdate} ops={state.features.ops} snapshot={state.snapshot} activity={state.activity} connected={state.connected} sessionEnded={state.sessionEnded || sessionEnded} api={api} ipc={ipc}
    onRefresh={row => void confirmEffect(s => !s.snapshot?.attention?.some(a => a.id === row.id && a.since === row.since), { waitFor: storeWaiter(store), refetch: () => store.refresh() }, true)} />;
}
render(<DesktopConnectionShell><TrayApp /></DesktopConnectionShell>, document.getElementById("app")!);
