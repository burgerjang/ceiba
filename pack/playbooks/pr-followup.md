---
name: pr-followup
when: The user wants an open pull request brought to a state that can be merged: its checks fail, a reviewer left comments, or it has conflicts.
flow: pr-followup
---
# Follow up a pull request

You own the pull request until it can be merged. Do not merge it, close it, release or deploy. Each of those needs its own request from the user.

1. Find the pull request. Run `gh pr view` on its branch. If the folder has several, ask the user which one.
2. Read its state before you change anything: `gh pr checks`, the review comments (`gh pr view --comments`), and whether it has conflicts with its base branch.
3. Work in this order: conflicts, then failed checks, then review comments. A later item is often gone once an earlier one is fixed.
4. For a conflict, merge the base branch into the branch of the pull request and resolve it. Do not rebase a branch that is already pushed: that needs a forced push.
5. For a failed check, read its log (`gh run view --log-failed`). Reproduce the failure with a command on this machine before you edit. Find the cause. Follow `skills/principles/references/fix-root-causes.md`. Do not skip, mute or retry a check to make it pass.
6. For a review comment, decide one of two things. Change the code, or answer with the reason you keep it. Check a claim of the reviewer before you act on it. Do not mark a thread resolved that you did not address.
7. Keep the pull request to its task. If a comment asks for work outside it, say so in an answer and tell the user.
8. Run the test command of the project after your last edit. See "The gate" below.
9. Commit in small commits and push without force. Then run `gh pr checks --watch` and wait for the result.
10. If a check still fails, go back to step 5. If the same check fails twice for the same reason, test the assumption that both fixes share. Follow `skills/principles/references/attack-the-premise.md`.
11. Answer each review comment you handled: what changed and in which commit, or why nothing changed.

## The gate

Ceiba checks this playbook. After you edit a code file, Ceiba refuses the end of your turn until two commands have passed after your last edit: a test command of the project, and `gh pr checks`. An edit from an earlier turn of this session counts too. A shell command that writes files is also an edit: a redirect, `tee`, `cp`, `mv`, `sed -i`, `perl -i`, `patch` or `git apply`. A formatter, such as `cargo fmt`, is not. Documents, other files and files outside the session folder do not count. If the session edited no code file, the end of the turn is not refused.

- Run each of the two commands as the last command of its shell call. Put no pipe, `;` or `||` after it.
- `gh pr checks` passes only when every check of the pull request passed. Push first; the checks run on the pushed commit.
- After an edit of a Terraform file (`*.tf`, `*.tfvars`), Ceiba also waits for `terraform fmt` or `terraform validate` to pass. The refusal names the command.
- If a check cannot pass for a reason outside the pull request, such as a broken runner, tell the user what blocks it and stop. Do not claim a pass.

Report: the URL of the pull request, each failed check and each comment with what you did about it, the result of the test command and of `gh pr checks`, and what is still open.
