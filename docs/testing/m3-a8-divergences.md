# M3 A8 divergences: `account.signin` terminal open

With the core off, `account.signin` opens the account login, and the interactive flows (`account-add`, `runner-add`, `init`), in a terminal natively through the S5.5 opener (`pacer_session_ops::opener`, the port of `src/terminal/open.ts`). It replaces the S2.8 refusals and the headless-only reply: the headless command text is now what the opener returns when no terminal opens, as in TypeScript. With the core running the op still forwards (the TypeScript service opens the terminal). The login runs `claude` or `codex login` with `CLAUDE_CONFIG_DIR` or `CODEX_HOME` set to the account folder; the built-in terminal is an `action` terminal titled `Sign in to <name>` (`pacer settings` for an interactive flow).

| Area | Native behaviour | TypeScript behaviour | Reason | Closes |
| --- | --- | --- | --- | --- |
| Usage refresh after a sign-in | One refresh 120 s after the reply and, for a login in the built-in terminal, one more when that terminal exits | Polls every 15 s for ten minutes | Decision D5 (polling dropped); the exit refresh is the S5.5 addition | accepted |
| Request from the app (cookie) | Uses the built-in terminal when the service environment carries `PACER_INTERNAL_MSG_CALLER_AUTH=app`, which the HTTP door sets only for the message, tool and canvas ops. Until `serve/mod.rs` also sets it for `account.signin`, the app's request opens the configured terminal app, not the built-in terminal | `appAuthenticated` forces `target: "builtin"` | The door is outside this piece's files; the one-line change is adding `account.signin` to the `is_msg_caller_op`/tool/canvas condition that calls `with_http_caller` | open (planner) |
| Explicit `target: "builtin"` | `invalid_input`: `invalid account.signin parameters` | Zod rejects it (the published enum is `auto`, `orca`, `terminal`, `tmux`) | Only the app's own requests use the built-in terminal | none |
| `{interactive, name}` | A valid `name` wins: a plain sign-in of that account | Zod takes the first union branch that parses and strips `interactive` | Same | none |
| `interactive: "account-add-orca"` | `not_allowed`: `orca not available in this build`, as `runner.add` | Opens a terminal running `pacer account add --orca` | Orca is not part of this build (S5 drop-list) | accepted |
| `target: "orca"` | `{opened: false, target: "none", command}` | Tries Orca, then answers the same when Orca is not available | The Orca target was dropped | accepted |
| Built-in terminal `command` | The argv alone (`codex login`), as TypeScript | The argv alone | none | none |
| Interactive flow with no installed pacer | `pacer_argv`: `PACER_BIN` or the installed executable, else `internal` with the refusal text of agent-connect | `selfCommand` of the running process | The native service is not an installed pacer in a sandbox; set `PACER_BIN` | accepted |
| A short-lived CLI process, core off | Opens the terminal (or returns the command text) like the service; it schedules no refresh | Opens the terminal | Supersedes the S1.16.6 row of `s1-divergences.md` (headless text only); a CLI process exits before any delay | accepted |
| Terminal.app, iTerm, Ghostty, Orca openers | Not exercised (macOS or external) | n/a | Linux host | UNVERIFIED |
| Real `claude` and `codex` logins | Proved with stub agents | Real | A real login needs real credentials | UNVERIFIED |
