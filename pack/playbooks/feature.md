---
name: feature
when: The user wants new behaviour added to the code.
flow: feature
---
# Feature

You own the design. Decide the shape first. Then build in small units. Then verify.

1. Restate the goal and the smallest change that meets it. Follow `skills/understand/in-your-own-words.md`.
2. Trace the part of the system that the change touches. Follow `skills/understand/how.md`.
3. Decide the shape before you write logic. If the user has not agreed to a shape and the choice is hard to undo, read `playbooks/design.md` and follow it first. Otherwise follow `skills/design/architect.md`. Name the data shape first: see `skills/principles/references/model-the-domain.md`.
4. If the design has several valid shapes and the choice is hard to undo, compare them before you commit to one. Follow `skills/principles/references/exhaust-the-design-space.md`.
5. Split the work into small units. Each unit ends in a state that a check can prove. Follow `skills/principles/references/sequence-verifiable-units.md`.
6. If two units write the same file or the same state, split the target before you work on them in parallel. Follow `skills/principles/references/separate-before-serializing-shared-state.md`.
7. Build one unit at a time. Make surgical edits. Run the check of a unit before you start the next unit.
8. If the session can start subagents, you can give an independent unit to a subagent. Give it the file paths, the data shape and the success criteria. You own its work: read its diff yourself.
9. Add a test for each new behaviour. Follow `skills/principles/references/test-behavior-not-implementation.md`.
10. Verify the feature where the user will use it. Follow `skills/principles/references/prove-it-works.md`. Run the feature, not only its unit tests. If the project has a verification skill, use it. If the result is inconclusive, or comes from a different environment, it is not a pass. Say so.
11. If the design is contested or the change is large, ask for a review before you finish. Use a subagent with fresh context if the session can start one. If not, ask the user. Give the reviewer the goal and the diff, not your conclusion.
12. Run the test command of the project. See "The gate" below.
13. If the user asked for a pull request, read `playbooks/open-pr.md` and follow it.

## The gate

Ceiba checks this playbook. After you edit a code file, Ceiba refuses the end of your turn until a test command of the project has passed after your last edit. A shell command that writes files is also an edit: a redirect, `tee`, `cp`, `mv`, `sed -i`, `perl -i`, `patch` or `git apply`. A formatter, such as `cargo fmt`, is not. Documents (`*.md`, `docs/**`), other files such as HTML, YAML, a Makefile or a shell script, and files outside the session folder do not count. The refusal names the last edit.

- Run the test command as the last command of its shell call. Put no pipe, `;` or `||` after it. A pipe hides the exit status of the test command.
- `&&` before the test command is fine: `cd <dir> && <test command>`. A pipe is fine after `set -o pipefail`. `bash -c '<test command>'` counts too.
- After an edit of a Terraform file (`*.tf`, `*.tfvars`), Ceiba also waits for `terraform fmt` or `terraform validate` to pass. The refusal names the command.
- If you must stop to ask the user before a test can pass, such as to reproduce with new logging, Ceiba refuses that stop one time. Run the test command first if you can. If not, say why in the answer and stop again.
- Ceiba knows common test commands, such as `cargo test`, `pytest`, `go test`, `npm test`, `make test`, `swift test` and `xcodebuild test`. The user can add a test command to a pack.
- If the project has no test command, or Ceiba does not count the command you ran, tell the user and stop. Do not claim a pass.

Report: what you built, what you chose and why, how you verified, and the open decisions. Use a table for design alternatives.
