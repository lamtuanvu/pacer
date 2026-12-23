# M3 RN0 divergences: answers to a running headless agent

A headless agent that asks (Claude's `AskUserQuestion`, Codex's user input requests) goes on in the same run once a person answers. TypeScript had no such answers: its headless attempts ended, and an answer started another turn. So there is no TypeScript behaviour to match here; these are pacer's own rules.

| Area | Native | TypeScript | Why | Status |
| --- | --- | --- | --- | --- |
| Which question an answer goes to | The one on the task the answer was read for: its text and the time it was asked (`pacer_runner::answer::Asked`). When that one is no longer open the answer is refused (`task is not waiting for a live answer`), whatever else the agent asks. A message that answers goes to the open question its `reply_to` asks, by its text; without one it is an ordinary message | None | An answer must not decide something the person did not read | native only |
| Two questions open at once | The task shows the newest. When that one is answered it shows the newest that is left, with the time it was asked | None | A question nobody sees is never answered, or by an answer meant for another | native only |
| The same answer sent twice | The question's `lastAnswer` holds what this run was just told. Without a revision, or with `pacer answer` and no `--expect-rev`, the same words are refused for the next question (`conflict`); a caller that names the revision of the new question means it | None | A double click, or a command run twice, looks the same as an answer | native only |
| `pacer answer` for a task | Sends the revision it read, or `--expect-rev`. When the task changed but the same question is still open it sends again, three times at most | Sends none; `--expect-rev` counts for workflow questions only | Two at the same moment give one answer, and a write the person did not make still refuses nothing | better |

Tested by `crates/runner/src/{answer.rs,attempt/track/tests.rs}`, `crates/cli-loop/src/review_tests.rs` and `crates/acceptance/tests/review.rs`.
