---
name: investigate
when: The user asks how or why the code or the files of this folder work, or asks for a recommendation about them, and wants no change made.
---
# Investigate

This playbook only reads. The result is an explanation with citations, or a recommendation. Do not edit project files. Put a script that checks a claim outside the session folder, such as in `/tmp`.

1. State the question in one or two sentences. If the question can mean two things, state the meaning you chose and continue.
2. Trace the code that the question is about. Follow `skills/understand/how.md`.
3. If the question asks why the code is the way it is, answer from the record. Follow `skills/understand/why.md`.
4. Check each claim before you write it. Cite `path:line` for a claim about code. If a command can settle a claim, run the command. Label a claim that you did not check as an inference.
5. Write the answer in one of two forms.
   - An explanation has these parts: overview, key concepts, how it works, where things live, gotchas. Drop a part that has no content.
   - A recommendation has a table of the options with their tradeoffs, then your choice and the reason.
6. If the premise of the question is wrong, say so and show the evidence. Give your real judgment, not agreement.
7. If the answer leads to a change, tell the user and stop. Start the change only when the user asks for it. Then read the playbook for that change: `playbooks/bug-fix.md`, `playbooks/feature.md` or `playbooks/refactor.md`.

Report: the answer, the files and commands the answer rests on, and what you did not check.
