# Laziness protocol

Apply this when you size a diff, or when you want to add an abstraction, a layer or a parameter that passes a signal through many calls. Prefer deletion and the smallest change that solves the problem.

- Make the smallest change that solves the problem. Fewer lines beat an elegant structure that adds lines.
- If removing code solves the problem, remove code.
- Make each decision in one place. If the same choice appears in several places, move it behind one source of truth. Pass the result as a plain value.
- Do not add an abstraction for one caller. Add it when a second real caller exists.
- Do not pass a new parameter through many layers to reach one leaf. Read the value where its owner keeps it.
- Revert a change that only "might help".

The test: can you remove a line of the diff and still solve the problem? If yes, remove the line.
