import { useEffect, useState } from "preact/hooks";
import type { ComponentType } from "preact";
import type { RouteQuery } from "../../router";
import { Button } from "../../ds/Button";
import { Alert } from "../../ds/Alert";
import { Skeleton } from "../../ds/Patterns";

type Props = { projectId?: string; board?: string; query: RouteQuery };
let resolved: ComponentType<Props> | null = null;

/** The canvas screen loads on first visit; it is a separate chunk. */
export function LazyCanvas(props: Props) {
  const [View, setView] = useState<ComponentType<Props> | null>(() => resolved);
  const [error, setError] = useState(false);
  const [attempt, retry] = useState(0);
  useEffect(() => {
    let active = true;
    setError(false);
    void import("./CanvasPage").then(
      m => { resolved = m.CanvasPage; if (active) setView(() => resolved); },
      () => { if (active) setError(true); },
    );
    return () => { active = false; };
  }, [attempt]);
  return View
    ? <View {...props} />
    : error
      ? <Alert tone="error" title="Could not load Canvas"><Button onClick={() => retry(n => n + 1)}>Try again</Button></Alert>
      : <Skeleton layout="list" label="Loading Canvas…" />;
}
