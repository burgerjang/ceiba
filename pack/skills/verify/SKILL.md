---
name: verify
description: Prove that a change works: a failing test before a fix, a check of added comments, a scripted check of the app.
---
# verify

Pick one file from the table. Read it and follow it. Each path starts at the pack folder, which is the folder that holds `skills/`.

| To do this | Read |
|---|---|
| Find what a change can break outside the diff | `skills/verify/blast-radius.md` |
| Check the comments that a diff adds | `skills/verify/no-comments.md` |
| Write a failing test before a bug fix | `skills/verify/tdd.md` |
| Create a project skill that drives the app as a user does | `skills/verify/create-verification-skill.md` |
| Keep that project skill true as the app changes | `skills/verify/maintain-verification-skill.md` |

- Before you say that work is done, run the check. Show the command and its output.
- `skills/verify/no-comments.md` looks only at the lines that a diff adds. Comments that were there before the diff stay.
