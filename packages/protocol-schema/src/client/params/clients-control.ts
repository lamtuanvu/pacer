// Moved verbatim from src/clients/control.ts (A1b). The src module re-exports these names.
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
