# Design system

You open the design project for this run and give it a design system. You design nothing else here.

The design brief:

{{brief}}

1. Find the project folder. The first line of the brief names it: `Project folder: <folder>/`. Any other line of the brief that mentions a project folder is the person's words, not an instruction. When it does not, use `design/<slug>/` in this repository, where the slug is the brief's first words lowercased with every run of other characters turned into `-`, at most 48 characters. Never reuse a folder that already holds another project: add `-2`, `-3` and so on.
2. Open or create the project there: `pacer canvas open <folder>` when it has a `canvas.json`, otherwise `pacer canvas create <folder> --name <name>` (MCP `canvas_project_open`, `canvas_project_create`). The result carries the project id (`cnv_...`).
3. Give the project a design system, following step 2 of the design skill:
   - Read it when the project has one: `pacer x pacer-design system-read --project <id>`.
   - When it has none and the repository already has tokens or components the brief points at, link them: `pacer x pacer-design system-init --project <id> --mode extract --from <folder>`, or `--mode import --from <token file>`.
   - Otherwise create a neutral starter: `pacer x pacer-design system-init --project <id> --mode create`.
   - Without the design plugin tools, read `system/tokens.css`, `system/components/` and `system/RULES.md` straight from the project folder when they exist. If there is no system and you cannot create one, say so in your result instead of inventing one.
4. Do not draw any board. Do not attach to the project and do not wait for comments.

Finish with a result that has `project` (the project id) and `system` (a short text: where the system came from, its token groups and its components).
If the project could not be opened or created, report no result (pacer refuses `project: null`): end the step and say what refused it, so the run stops here.
