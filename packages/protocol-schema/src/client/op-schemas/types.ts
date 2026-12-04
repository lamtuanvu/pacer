import type { z } from "zod";

export interface OpSchema<P extends z.ZodTypeAny = z.ZodTypeAny> { description: string; params: P }
export const schema = <P extends z.ZodTypeAny>(d: OpSchema<P>) => d;
