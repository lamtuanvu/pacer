import { expect, test } from "bun:test";
import { main } from "../src/cli";
import { fakeCtx } from "./helpers";

// The old desktop updater's paired native bootstrap is gone (ADR 0036). Its input is still
// scrubbed so it never reaches a child, and it no longer changes what a command does.
for (const value of [JSON.stringify({schema:1,argv:["/tmp/pacer","serve"],frontVersion:"0.8.0"}), "{"]) {
  test(`a leftover native bootstrap input is removed and ignored (${value.length} bytes)`, async () => {
    const ctx = fakeCtx();
    ctx.env.PACER_INTERNAL_NATIVE_BOOTSTRAP = value;
    process.env.PACER_INTERNAL_NATIVE_BOOTSTRAP = value;
    const result = await main(["--pacer-identity"], ctx);
    expect(result.code).toBe(0);
    expect(JSON.parse(result.out)).toMatchObject({ schema: 1, role: "cli" });
    expect(ctx.env.PACER_INTERNAL_NATIVE_BOOTSTRAP).toBeUndefined();
    expect(process.env.PACER_INTERNAL_NATIVE_BOOTSTRAP).toBeUndefined();
  });
}
