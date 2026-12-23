# Open PR / publish

Publishing was approved by the person on a `must` step. Publish this run through the engine CLI (which reads `expect_rev` for you):

```
pacer run publish <runId> --title "<short PR title>" --body-file <path-to-body.md> [--draft]
```

- `<runId>` is this run's id from the step instruction line (`This step is open_pr of run <id>`) or from `PACER_RUN_ID` / your run grant environment.
- Write the PR body (including the live-validation / evidence summary when available) to a temp file and pass it as `--body-file` (max 60 KiB).
- Pass `--draft` when opening a draft PR; omit it for a ready-for-review PR.
- Do not push outside this publishing gate.

Always finish with `pacer step result`, and always set `published`:

- Success (the command printed the pull request URL or remote ref): `pacer step result --json '{"published": true, "pr_url": "<url>"}'`.
- Failure (conflict, not allowed, missing opt-in, body too large, any other error): do not invent a PR URL. `pacer step result --json '{"published": false, "error": "<the command's error>"}'` and stop.

A result that is not `published: true` returns the run to the publish approval (at most 3 times). pacer does not finish an approved run until the publication has really happened. When the repository has no remote named origin, another approval cannot help: report the failure the same way and pacer ends the run with that reason.
