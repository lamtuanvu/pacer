import type { Caller } from "./places";

/**
 * Asks the service to summarise a chat. A turn that has only just ended can still hold the service's one slot, so that
 * refusal is asked again once, unless the caller has given up meanwhile (`gone`).
 */
export async function summariseChat(api: Caller, id: string, gone: () => boolean = () => false): Promise<{ summarised: boolean; reason?: string }> {
  const ask = () => api.call<{ summarised: boolean; reason?: string }>("assistant.summarise", { id });
  const result = await ask();
  if (gone() || result.summarised || !/still answering/i.test(result.reason ?? "")) return result;
  await new Promise(resolve => setTimeout(resolve, 1500));
  return gone() ? result : ask();
}
