# Revise the designs

The person reviewed the designs and asked for a revision. You work on the run's branch, which holds the chosen variant's boards and everything merged since. You revise the boards the person and the critique pointed at, and only those. Your work is committed for you when you finish, and the person accepts it: that merges it into the run branch, and only then is the design asked about again.

The design brief:

{{brief}}

The project, the critique, and the person's answer to the review:

{{steps.system.result}}

{{steps.critique.result}}

{{steps.review.result}}

1. Attach so your replies are accepted: `pacer canvas attach <id>` (MCP `canvas_attach`); it prints a lease. Then list the open comment threads: `pacer canvas comments <id> --state open` (MCP `canvas_comments_list`). Open threads are the person's comments. Also read the person's answer to the review above: when it carries a note, that note is the request, and it applies to the whole design when no thread is open.
2. Revise the boards the threads, the note or the critique name. Keep every other board as it is. Use only the design system's tokens and components.
3. Check each revised board as in step 5 of the design skill: screenshot (`pacer canvas screenshot <id> <board>`), `pacer canvas check`, findings. Fix every `block` finding. Set the board `ready` again only when none is open. Never set `approved`.
4. For each thread you acted on, reply with what you changed (`pacer canvas reply <thread> <text> --lease <lease>`, MCP `canvas_comment_reply`) and mark it addressed with the board's current revision (`pacer canvas addressed <thread> --revision <hash>`, MCP `canvas_comment_addressed`). Only the person resolves a thread.
5. Do not wait for comments here: end the step when the boards are ready.

Finish with a result that has `boards`: the list of board ids you revised.
