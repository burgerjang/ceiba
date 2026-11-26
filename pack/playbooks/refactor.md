---
name: refactor
when: The user wants the structure of the code changed and its behaviour kept the same.
flow: refactor
---
# Refactor

The structure changes. The behaviour does not. If the work shows a missing feature or a real bug, split it out. Finish the structural change first. Then read `playbooks/feature.md` or `playbooks/bug-fix.md`. A redesign that changes behaviour is a feature.

1. Run the test command of the project before your first edit. Keep the output. This run is the baseline.
2. Pin the behaviour. Trace the code to learn its contract: follow `skills/understand/how.md`. If no test covers the behaviour, write a characterization test, a snapshot, or a script that compares old output with new output. A type check or a lint is not a pin.
3. Name the structure that the code lacks. Follow `skills/principles/references/model-the-domain.md`. Keep boring code when its shape is clear and local. The new shape must delete branches or invalid states, not add indirection.
4. Name the target shape: the module layout, the types and the call graph that you would build today. Follow `skills/principles/references/foundational-thinking.md` and `skills/principles/references/redesign-from-first-principles.md`.
5. If the target shape crosses a function boundary, sketch it first. Follow `skills/design/architect.md`.
6. Subtract before you add. Delete dead code, wrappers with one caller, redundant validators and orphan references before you add the new shape. Follow `skills/principles/references/subtract-before-you-add.md`.
7. Make the smallest change that reaches the target shape. Follow `skills/principles/references/laziness-protocol.md`. Revert a cleanup that only "might help".
8. Move in small steps that keep the behaviour. Keep the pin green after each step.
9. For an API change, migrate every caller and delete the old API in the same change. Add no compatibility shim and no parallel old and new paths. Follow `skills/principles/references/migrate-callers-then-delete-legacy-apis.md`.
10. After a rename, search for the old name in strings, comments and documents. A rename misses those.
11. Prove on the real artifact that the behaviour did not change. "It compiles" is not proof. Follow `skills/principles/references/prove-it-works.md`. For a large change, compare old output with new output by a script.
12. Confirm that the change is worth keeping. The measure is lower reader load: see `skills/principles/references/minimize-reader-load.md`. If the diff lowers reader load nowhere, revert the diff.
13. Run the test command of the project. See "The gate" below.
14. If you commit, commit the subtraction first, then the new shape, then the follow-up cleanup. Follow `skills/principles/references/sequence-verifiable-units.md`.
15. If the user asked for a pull request, read `playbooks/open-pr.md` and follow it.

## The gate

Ceiba checks this playbook. After you edit a code file, Ceiba refuses the end of your turn until a test command of the project has passed after your last edit. A shell command that writes files is also an edit: a redirect, `tee`, `cp`, `mv`, `sed -i`, `perl -i`, `patch` or `git apply`. A formatter, such as `cargo fmt`, is not. Documents (`*.md`, `docs/**`), other files such as HTML, YAML, a Makefile or a shell script, and files outside the session folder do not count. The refusal names the last edit.

- Run the test command as the last command of its shell call. Put no pipe, `;` or `||` after it. A pipe hides the exit status of the test command.
- `&&` before the test command is fine: `cd <dir> && <test command>`. A pipe is fine after `set -o pipefail`. `bash -c '<test command>'` counts too.
- After an edit of a Terraform file (`*.tf`, `*.tfvars`), Ceiba also waits for `terraform fmt` or `terraform validate` to pass. The refusal names the command.
- If you must stop to ask the user before a test can pass, such as to reproduce with new logging, Ceiba refuses that stop one time. Run the test command first if you can. If not, say why in the answer and stop again.
- Ceiba knows common test commands, such as `cargo test`, `pytest`, `go test`, `npm test`, `make test`, `swift test` and `xcodebuild test`. The user can add a test command to a pack.
- If the project has no test command, or Ceiba does not count the command you ran, tell the user and stop. Do not claim a pass.

Report: the structure that changed, the pin, the proof that the behaviour is the same, the change in reader load, and what you kept and what you reverted.
