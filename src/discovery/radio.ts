/**
 * The LAN radio runs in the Rust service (S5.4), which also answers every `discovery.*` operation. What
 * remains here is the contact clock the attention rules read: the radio counts as available when it pulled its
 * config within the last 30 s. The Rust service raises the "advertise on this network?" question itself, so
 * nothing in this process ever reports contact; this goes with the TypeScript attention rules.
 */
export interface RadioNetwork { key: string; label: string }

let lastContact: number | null = null;
let lastNetwork: RadioNetwork | null = null;
export function resetRadioForTests(): void { lastContact = null; lastNetwork = null; }
/** The network the radio last pulled its config on. */
export function radioNetwork(): RadioNetwork | null { return lastNetwork; }
export function radioStatus(): { available: boolean; lastContact: number | null } {
  return { available: lastContact !== null && Date.now() / 1000 - lastContact < 30, lastContact };
}
