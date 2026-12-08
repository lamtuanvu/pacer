import { z } from "zod";

export const clientAction = z.discriminatedUnion('type', [
  z.object({type: z.literal('theme.get')}),
  z.object({type: z.literal('theme.set'), value: z.enum(['system', 'light', 'dark'])}),
  z.object({type: z.literal('navigate'), route: z.string().min(1).max(2048).regex(/^\/(?!\/)[^\u0000-\u001f]*$/)}),
  z.object({type: z.literal('window'), action: z.enum(['show', 'minimize', 'toggle-maximize', 'close'])}),
  z.object({type: z.literal('tray'), action: z.enum(['show', 'hide'])}),
  z.object({type: z.literal('launch-at-login'), enabled: z.boolean()}),
  z.object({type: z.literal('quit')}),
]);
export type ClientAction = z.infer<typeof clientAction>;
/** Internal: only the service asks for a layout report (src/canvas/report.ts), so it is not in the public union above. */
export interface ReportAction { type: 'canvas.report'; project: string; view: string; board: string; hash: string; viewport: { w: number; h: number }; theme: 'light' | 'dark'; /** What is left of the caller's wait when a page claims it. */ timeout_ms: number }
