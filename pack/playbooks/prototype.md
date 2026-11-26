---
name: prototype
when: The user wants throwaway code that compares approaches before a decision.
---
# Prototype

A prototype answers one question with throwaway code. You own the decision, not the code. In this playbook, speed matters more than code quality. Write no tests, no abstractions and no cleanup. The real build follows `playbooks/feature.md`.

1. State the decision that the prototype exists to make: which approach, which behaviour, which timing or which layout. If there is no decision to make, stop and read `playbooks/feature.md`.
2. List two or three approaches that differ in kind. Include one that the user did not ask for. See `skills/principles/references/exhaust-the-design-space.md`.
3. Build each approach in a scratch folder outside the session folder, such as `/tmp/prototype-<question>/`. Inside the session folder, Ceiba counts the code as an edit and asks for the project test. Write the smallest script that exercises the question. Use no production framework.
4. Run each approach on the same input. Label each result with the name of its approach.
5. Observe the thing that you are deciding. Log the timing, print the output or count the result. The observation is the test here, not an assertion.
6. If an approach does not work, throw it away and try another. Do not repair throwaway code.
7. Present the approaches, the evidence, the tradeoffs and your recommendation. Say plainly that the prototype is throwaway. Give the path of the scratch folder.
8. After the user chooses, read `playbooks/design.md` to record the decision and the shape, or read `playbooks/feature.md` when the shape is already clear.

## Only when the decision is about a screen

Do these steps only when the project has a screen and the decision is about that screen.

1. If the direction is open, gather references first. Summarize the themes, palettes and layouts. Let the user pick directions before you build.
2. Build the variants as plain HTML, CSS and JavaScript, or the lightest stack that shows the idea.
3. Put the variants behind one switcher, such as buttons or a key. Label each variant.
4. If the session has a browser tool, take a screenshot of each variant and drive the interaction. If not, tell the user how to open each variant.
