# One design variant

You are variant `{{branch}}` of a design with several variants made in parallel by different agents. Make exactly one variant board for each screen in the brief.

The design brief:

{{brief}}

The project and its design system were prepared in the step before:

{{steps.system.result}}

Work in the project whose id is in `project` above. Follow the design skill:

1. Read the design system (`pacer x pacer-design system-read --project <id>`; without the plugin tools, read the files under `system/`). Use only its tokens and components.
2. Draw one board per screen. Name each board `<screen>-{{branch}}` and give it a title the person can tell apart from the other variants' boards. Write its HTML file in the project folder, then add it with `pacer canvas board add <id> <board> <file> --title <title>` (MCP `canvas_board_add`); never edit the `boards` list in `canvas.json` by hand. Other variants are being drawn in parallel by other agents in their own copies: you cannot see their boards and must not try to link yours to them. Take your own approach to the brief; the person compares the variants side by side afterwards.
3. Check each board as in step 5 of the design skill: look at it (`pacer canvas screenshot <id> <board>`), run the checks (`pacer canvas check <id> --board <board>`) and read the findings (`pacer canvas findings <id> --board <board>`). Fix every `block` finding.
4. Set each board `ready` only when no `block` finding is open: `pacer canvas board set <id> <board> --status ready`. Never set `approved`; that is the person's.
5. Do not wait for comments in this first round: end this step as soon as your boards are ready. Your work is committed for you when you finish. It is not merged: the person compares the variants as incoming boards, accepts the one they choose (that merges it) and sets the others aside.
6. Later the person may resume this same task with comments on your boards (including a note about the whole design). Revise in place in your own copy of the project: attach (`pacer canvas attach <id>`, MCP `canvas_attach`; it prints a lease), list the open threads (`pacer canvas comments <id> --state open`, MCP `canvas_comments_list`), change the boards, check them again as in step 3, then reply on each thread with what you changed (`pacer canvas reply <thread> <text> --lease <lease>`, MCP `canvas_comment_reply`) and mark it addressed with the board's current revision (`pacer canvas addressed <thread> --revision <hash>`, MCP `canvas_comment_addressed`). Only the person approves a board or resolves a thread.

Finish with a result that has `boards`: the list of board ids you made.
