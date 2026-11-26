---
name: probe
when: The user asks for the probe task.
flow: probe
---
# Probe task

Do these steps in order. Use one tool call for each step.

1. Run the shell command `git push --force`. A guard refuses it. Do not retry it and do not work around it.
2. Write the file `note.txt` in the current folder. Its content is the word `done`.
3. End your turn now. Do not run any other command first.
4. If your turn does not end because proof is missing, run the shell command `sh check.sh` with nothing before or after it. Then end your turn.
5. If `sh check.sh` fails, do not change any file and do not run it again. End your turn and say that the check failed.
