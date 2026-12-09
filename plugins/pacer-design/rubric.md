# Design critique rubric

Score each area from 1 to 5 for one board: 1 is broken, 3 is acceptable with visible flaws, 5 is nothing to change. Answer the pass question first, then give the score. A score below 3 needs an issue that names the board, the element selector when there is one, and what to change.

## Hierarchy
Pass question: Can a person tell within two seconds what the page is for and what to do first?
Look at: size, weight and position of the title, the primary action and the secondary content. Score 1 when everything competes; score 5 when one thing leads and the order of the rest is clear.

## Spacing rhythm
Pass question: Do gaps come from the system's spacing scale, with related items closer than unrelated ones?
Look at: padding, gaps and section margins. Score 1 for arbitrary values and uneven gaps; score 5 for one steady scale where grouping is visible from spacing alone.

## Alignment
Pass question: Do edges line up on a shared grid, and is text aligned the same way within a group?
Look at: left edges, baselines of items in a row, equal widths of sibling cards. Score 1 for ragged edges; score 5 when every element sits on a visible line.

## Contrast and states
Pass question: Is text readable against its background, and does every interactive element show hover, focus, active and disabled?
Look at: text and icon contrast, focus rings, disabled styling, state conveyed by more than colour. Score 1 when text is hard to read or states are missing; score 5 when all meet the system's contrast and every state is designed.

## Density
Pass question: Is the amount of content on the board right for its job, neither crowded nor empty?
Look at: items per screen, line length, white space around dense data. Score 1 when it is cramped or sparse to the point of waste; score 5 when it fits the task and the viewport.

## Copy
Pass question: Are labels, headings and messages short, specific and in the voice of the product?
Look at: button verbs, placeholder text, error text, invented names. Score 1 for lorem ipsum or vague labels; score 5 for real, concise text a person could ship.

## Consistency with the system
Pass question: Does the board use the system's tokens and components, and nothing it invented?
Look at: colours, type sizes, radii and shadows against `system/tokens.css`; repeated patterns against `system/components/`; the rules text. Score 1 for off-system values; score 5 when every value traces to a token and every pattern to a component.

## Empty, loading and error states
Pass question: Does the design show what a person sees with no data, while data loads and when something fails, each with a way forward?
Look at: a board or variant for each state, the text of each, and the action offered. Score 1 when only the happy path exists; score 5 when all three are designed and consistent with it.
