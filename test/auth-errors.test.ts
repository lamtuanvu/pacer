import { expect, test } from "bun:test";
import { attemptAuthError, markAuthFailed, readAuthFailures } from "../src/usage/auth";
import { fakeCtx } from "./helpers";

const EXPIRED_LOGIN = "Failed to authenticate: this login reached its time limit and cannot be renewed. Run `claude auth login` to sign in again, or use `claude setup-token` and set CLAUDE_CODE_OAUTH_TOKEN for unattended jobs";

test("Claude's combined login-failure phrasing matches the narrow attempt pattern", () => {
  for (const text of [EXPIRED_LOGIN,
    "Failed to authenticate: this login reached its time limit and cannot be renewed",
    "this login reached its time limit and cannot be renewed"]) {
    expect(attemptAuthError.test(text)).toBe(true);
  }
  const ctx = fakeCtx();
  markAuthFailed(ctx, "work", EXPIRED_LOGIN, {attempt: true});
  expect(readAuthFailures(ctx)).toEqual({work: ctx.now});
});

test("attempt auth detection ignores ordinary work text that mentions auth or renewal", () => {
  for (const work of [
    "Refactored authenticate() and its authentication middleware",
    "Added tests for the failed authentication path",
    "The API checks the authentication header before allowing a request",
    "Updated the docs: users sign in once per machine",
    "I wrote a test verifying the token failed to authenticate correctly",
    "The refresh token cannot be renewed after 7 days",
    "the subscription cannot be renewed",
    "Debugging: request failed to authenticate due to bad nonce",
  ]) expect(attemptAuthError.test(work)).toBe(false);
});
