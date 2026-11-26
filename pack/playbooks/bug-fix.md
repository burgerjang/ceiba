---
name: bug-fix
when: The user reports wrong behaviour and wants it fixed.
flow: bug-fix
---
# Bug fix

Every line you change must trace to evidence from a run. A change that "might help" is a hypothesis, not a fix. If the evidence refutes a hypothesis, revert the change that the hypothesis caused.

1. Reproduce the failure yourself with a command. Keep the output. If a test can show the failure, use the test command of the project.
2. If the failure does not reproduce, narrow the conditions or add logging until it does. Ask the user to reproduce only when you can state why you cannot.
3. If a cheap test can show the failure, write the failing test before the fix. Follow `skills/verify/tdd.md`.
4. Find the cause. List the candidate causes. Rule them out one at a time with evidence from a run. Take first the check that removes the most candidates. Follow `skills/principles/references/fix-root-causes.md`.
5. If the failure is a regression, read the history of the code. Follow `skills/understand/why.md`.
6. If two fixes failed for the same reason, test the assumption that both fixes share. Follow `skills/principles/references/attack-the-premise.md`.
7. State the cause in one sentence before you edit.
8. If the fix crosses a function boundary, decide its shape first. Follow `skills/design/architect.md`.
9. Make the smallest change that removes the cause. Do not add a guard, a retry or a fallback that hides the cause.
10. Run the command from step 1 again. Show that it now passes. Follow `skills/principles/references/prove-it-works.md`. If the result is inconclusive, or comes from a different environment, it is not a pass. Say so.
11. Run the test command of the project. See "The gate" below.
12. If you commit, commit the failing test before the fix.
13. If the user asked for a pull request, read `playbooks/open-pr.md` and follow it.

## The gate

Ceiba checks this playbook. After you edit a code file, Ceiba refuses the end of your turn until a test command of the project has passed after your last edit. A shell command that writes files is also an edit: a redirect, `tee`, `cp`, `mv`, `sed -i`, `perl -i`, `patch` or `git apply`. A formatter, such as `cargo fmt`, is not. Documents (`*.md`, `docs/**`), other files such as HTML, YAML, a Makefile or a shell script, and files outside the session folder do not count. The refusal names the last edit.

- Run the test command as the last command of its shell call. Put no pipe, `;` or `||` after it. A pipe hides the exit status of the test command.
- `&&` before the test command is fine: `cd <dir> && <test command>`. A pipe is fine after `set -o pipefail`. `bash -c '<test command>'` counts too.
- After an edit of a Terraform file (`*.tf`, `*.tfvars`), Ceiba also waits for `terraform fmt` or `terraform validate` to pass. The refusal names the command.
- If you must stop to ask the user before a test can pass, such as to reproduce with new logging, Ceiba refuses that stop one time. Run the test command first if you can. If not, say why in the answer and stop again.
- Ceiba knows common test commands, such as `cargo test`, `pytest`, `go test`, `npm test`, `make test`, `swift test` and `xcodebuild test`. The user can add a test command to a pack.
- If the project has no test command, or Ceiba does not count the command you ran, tell the user and stop. Do not claim a pass.

Report: what was wrong, the cause, the fix, and how you verified. Paste the failing output and the passing output.
