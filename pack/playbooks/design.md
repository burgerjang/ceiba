---
name: design
when: The user wants to decide the shape of a change, or asks for a design or a design document, before code is written.
flow: design
---
# Design

You own the design, not the code. Write no code of the project in this playbook. A prototype outside the session folder is allowed: see `playbooks/prototype.md`.

1. Restate the goal, the constraints and the end state in your own words. Follow `skills/understand/in-your-own-words.md`. If a fact is missing, ask for it. Do not guess.
2. Trace the part of the system that the change touches. Follow `skills/understand/how.md`.
3. Name the data shape first. See `skills/principles/references/model-the-domain.md`.
4. Compare two or three shapes that differ in kind. Follow `skills/principles/references/exhaust-the-design-space.md`. Then sketch the types, signatures and module boundaries of the best one. Follow `skills/design/architect.md`.
5. Test the premise of the request before you commit to a shape. See `skills/principles/references/attack-the-premise.md`.
6. Draw the topology of the shape you recommend. Follow `skills/drawit/SKILL.md`. Do this for every design, also when the user asked for no document.
   - Show the parts, the boundaries between them, and what goes from one part to another.
   - Draw only what you traced in step 2 and what the shape adds. Mark the parts that the change adds or alters.
   - Save the figure as an `.html` file under `docs/`, such as `docs/assets/<design>/topology.html`.
7. If the user wants a document, write it under `docs/`, so that the figure next to it is under `docs/` too. Follow `skills/write/technical-writing.md`. Link the figure from the document.
8. Show the shapes in a table, the path of the figure, your recommendation, and the decisions that are the user's. Ask the user to choose. Then end the turn.
9. After the user agrees, read `playbooks/feature.md` and build the chosen shape. If the user asks for changes instead, read this playbook again and change the design.

## The gate

Ceiba checks this playbook. Until the user answers after the figure, Ceiba refuses edits of every file that is not a document. An answer to a question before the figure does not count. Edits to documents are allowed: files that match `*.md` or `docs/**`, and files outside the session folder.

- If Ceiba refuses a code edit, do not look for another way to write the code. Show the design and ask.
- The end of a turn is never refused for a missing answer. Only the user can give it.
- The figure is an `.html` file. It is a document only under `docs/`, so save it there. Anywhere else in the session folder it is not a document, and Ceiba refuses it until the user answers.
- Ceiba checks the figure. The `figure` stage is met by a change to an `.html` file under `docs/`. Until then Ceiba refuses the end of your turn one time.
- If you cannot draw the figure yet, such as when you must ask the user first, say that and stop. Do not draw a figure from guesses to end the turn.
- The first answer of the user after the figure ends the design flow, also an answer that asks for changes. Code edits then need a passing test after the last edit. To hold code edits again, read this playbook again.
- In a session that keeps going without the user, Ceiba ends the design flow at once and holds no edit. Still write no code: report the design and stop.

Report: the goal as you understood it, the shapes you compared, the path of the topology figure, your recommendation and why, and the open decisions.
