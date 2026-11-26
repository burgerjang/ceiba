---
name: drawit
description: Draw a topology, a flow or a call sequence as one HTML figure, such as the figure of a design.
---
# drawit

One figure is one HTML file that stands alone. Copy a template. Change only its `DATA` block. A figure links no other file.

## 1. Collect the content

- Take the nodes, the arrows and the groups only from facts that you checked. Do not draw a connection that you guessed.
- Use at most 4 kinds of arrow (`kinds`).
- 8 to 12 nodes fit one figure. If there are more, split the figure.
- Give a `tone` only to the nodes that change. Leave it out for the others.

## 2. Pick the form

1. If the user names a form, use that form.
2. If the figure file is already there, keep its form. The form is in `<meta name="topology-form">` of the file.
3. For a new figure, pick one of the 4 forms with the command below. Do not choose by the kind of content.

```bash
od -An -N1 -tu1 /dev/urandom | awk 'NF {print $1 % 4}'
```

| Result | Form | Template |
|---|---|---|
| 0 | 02 pipeline graph | `templates/02-actions-graph.html` |
| 1 | 04 beam | `templates/04-beam.html` |
| 2 | 06 sequence | `templates/06-sequence.html` |
| 3 | 08 node editor | `templates/08-node-editor.html` |

4. If the user asks for another form, run the command again. If the same form comes out, run it one more time.

## 3. Copy the template

- The templates are in `skills/drawit/templates/`: the `templates` folder next to this file.
- Put the figure file next to the document. Example: `<document folder>/assets/<document name>/<figure name>.html`.

## 4. Change the DATA block

- Change only the lines between the `// ===== DATA` line and the `// ===== LAYOUT` line. Do not change the kit block or the code below it.
- Delete all of the example content. Leave no name of the example.
- Replace the `const LAYOUT` line with `const LAYOUT = {};`. Try the automatic layout first. An example LAYOUT that stays gives `data-error`.

| Key | Meaning |
|---|---|
| `title`, `desc` | The title and a one-line description |
| `groups: [{ id, label, sub }]` | The groups (boundaries). The order of the list is the order from left to right |
| `nodes: [{ id, group, label, sub, note }]` | A node without `group` stands outside the groups. `sub` is a one-line description, `note` is a remark |
| `tone` of a node | `new` (it changes), `warn` (caution, approval), `ext` (another system). Empty is the default |
| `role` of a node | `actor` (a person), `approval` (a point of approval) |
| `after` of a node | Puts the node behind that node, also without an arrow |
| `icon` of a node | Form 04 only. `user tag box upload pulse lock up undo eye globe db server cloud queue gear dot` |
| `kinds: { name: 'legend text' }` | At most 4. The order sets the line style |
| `edges: [{ from, to, kind, label }]` | Without `id`, the arrows are named `e1`, `e2` in order |
| `when` of an arrow | A condition. Form 06 draws it as an `opt` frame |
| `steps: [{ title, nodes, edges }]` | Step-by-step play. Without it there are no step buttons |
| `fail` of a step | The node that shows as failed in that step. Form 02 only |
| `tones: { new: 'text', warn: 'text' }` | The label texts of form 02 |

## 5. Check the figure

1. Run this command. Write the path of the program in each command: Ceiba refuses a command whose program is a variable.

```bash
"/Applications/Google Chrome.app/Contents/MacOS/Google Chrome" --headless=new --user-data-dir="${TMPDIR:-/tmp}/drawit-check" --no-first-run --window-size=1100,700 \
  --virtual-time-budget=3000 --dump-dom "file://<absolute path of the figure file>" 2>/dev/null \
  | grep -o '<html[^>]*>' | grep -o 'data-[a-z]*="[^"]*"'
```

2. Look for `data-ready="1"`. If there is a `data-error`, correct DATA as its text says.
3. Compare `data-nodes` and `data-edges` with the counts in DATA. They must be equal.
4. If there is a `data-warn`, correct LAYOUT with the table "LAYOUT of each form" below. Start again from step 1 until the warning is gone.
   If LAYOUT cannot remove the warning, pick the form again. Tell the user that you did.
5. Take a screenshot. For `<height>`, use the value of `data-height`.

```bash
"/Applications/Google Chrome.app/Contents/MacOS/Google Chrome" --headless=new --user-data-dir="${TMPDIR:-/tmp}/drawit-check" --no-first-run --window-size=1100,<height> \
  --virtual-time-budget=3000 --screenshot="<png path>" "file://<absolute path of the figure file>" 2>/dev/null
```

6. Look at the screenshot yourself. If text is cut or overlaps, correct LAYOUT.

## 6. Put the figure in the document

```html
<iframe src="assets/<document name>/<figure name>.html" title="<title of the figure>" style="display:block;width:100%;height:<height>px;border:0"></iframe>
<p><a href="assets/<document name>/<figure name>.html">Open the figure alone</a></p>
```

- For `<height>`, use the value of `data-height`.
- Tell the user the path of the figure file and the form that was picked. Say that another form can be picked.

## LAYOUT of each form

| Form | Key | Meaning |
|---|---|---|
| 02 | `stack: ['group id']` | Draws that group as one card. Use it for the last group |
| 02 | `place: { node id: [column, row] }` | The place of a card, counted from 1. If a line crosses a card, move the row |
| 04 | `at: { node id: [x, y] }` | The center of the circle. With `at`, long arrows do not go around by themselves |
| 04 | `bend: { arrow id: 'M… path' }` | The path of the curve, written by hand |
| 06 | `order: [node id…]` | The order of the participants |
| 06 | `gap: number` | The distance between lifelines. The default is 134. Make it larger for long text |
| 06 | `notes: [{ over, after, text }]` | A note over the node `over`, after the arrow `after` |
| 08 | `at: { node id: [x, y] }` | The top left corner of the node. With `at`, long curves do not go around by themselves |

## What each form suits (for reference)

Do not use this table when you pick a form. Use it when the user asks which form fits.

| Form | Figures it suits |
|---|---|
| 02 | An order of runs and a state of each run (jobs, steps). The flow goes one way |
| 04 | An overview of what connects to what. Little text |
| 06 | An order in time, calls between parts |
| 08 | The kinds of input and output, the properties of nodes, groups (boundaries) |

## Limits

- The forms were tried with a figure of 9 nodes and one of 10 nodes. Larger figures were not tried.
- The figures were checked only in Chrome on macOS. There is no dark theme.
- On a phone the figure is small.
- Form 04 does not show the direction when nothing moves. Do not use it in a document that will be printed.
- A group inside a group cannot be drawn.
- In form 02, the lines of a flow that splits overlap. When form 02 is picked, check this in the screenshot.
- The texts inside the templates are Korean: the hint under the figure, the names of the step buttons and the `data-error` texts.
