# Design critique

You critique the boards of this design run. You are a separate task from every author of these boards, and you only read. You never edit a board: do not change board files, `canvas.json`, status or the design system. Write down what you found in your result and leave every change to the authors.

The design brief:

{{brief}}

The project and the variant results:

{{steps.system.result}}

{{steps.variants.result}}

1. List the boards of the project: `pacer canvas boards <id>` (MCP `canvas_get`). Critique every board listed in the results above, except those of a branch in `rejectedBranches`: the person did not choose that variant, so its boards are not part of the design. Do not critique them and do not report that branch as missing or failed. Any other branch in `failedBranches` failed: its boards may be missing or partial, so critique what exists and say in your result which branch is missing.
2. Read the rubric: `pacer x pacer-design critique-rubric` (MCP `plugin__pacer-design__critique-rubric`). Without that tool, use these eight areas: hierarchy, spacing rhythm, alignment, contrast and states, density, copy, consistency with the system, empty, loading and error states.
3. For each board look at it (`pacer canvas screenshot <id> <board>`, then read the image) and read its findings (`pacer canvas findings <id> --board <board>`). Score each area from 1 to 5.
4. Put your issues in your result. Only the person adds comment threads, so you cannot start one; do not attach to the project, reply on, resolve or address anyone's thread, and leave the person's comments alone.

Finish with a result that has `scores` (for each board id, the score of each area) and `issues` (a list of objects with `board`, `selector` when there is one, and `note`). The person reads your result next to the boards, and the author of a revision reads it as input.
