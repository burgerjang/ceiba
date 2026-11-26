---
name: open-pr
when: The user wants a finished change put up as a pull request.
flow: open-pr
---
# Open a pull request

Use this playbook only when the user asked for a pull request. A pull request pushes commits to a remote that other people read. Do not merge, release or deploy. Each of those needs its own request from the user.

1. Check the branch. If you are on the default branch, create a branch for this change. Keep unrelated changes out of the branch.
2. Read the whole diff. Remove debug output, dead code, stray files and changes outside the task.
3. Check the comments that the diff adds. Follow `skills/verify/no-comments.md`.
4. If other code depends on what the diff changes, find what the change can break. Follow `skills/verify/blast-radius.md`.
5. Run the test command of the project. See "The gate" below.
6. Commit in small commits that each stand alone. Order the commits so that the sequence proves the work: see `skills/principles/references/sequence-verifiable-units.md`. Do not commit a file that holds a secret.
7. Write the title as `type(scope): subject`. Name a real symbol when one symbol carries the change.
8. Write the body as a briefing that a reviewer reads in one minute. Keep it under 40 lines. Follow `skills/write/technical-writing.md`.
9. Use these `##` headings in the body, in this order. Drop a heading that has no content.
   - `Why`
   - `What changed`
   - `Scope`
   - `Tradeoffs`: only the rejected alternatives that a reviewer would ask about.
   - `Blast radius`
   - `Verification`: the commands you ran and their results.
10. Link logs and long tables from the body. Do not paste them.
11. Push the branch. Open the pull request with `gh pr create`.
    - If this session edited code, Ceiba refuses the first `gh pr create` of a turn until a verifier passed. The verifier is another CLI that Ceiba starts to run the proof of this session again.
    - After that refusal, tell the user that the verifier runs, and end the turn. Run `gh pr create` again in the same turn only when the user told you to open the pull request without a verdict.
    - When Ceiba gives you the verdict, go on from this step. If the verdict says that the proof failed, find out why before you open the pull request.
12. Show the page of the pull request to the user in Chrome. Do this for every pull request you open.
    - On macOS, run `GH_BROWSER='open -a "Google Chrome"' gh pr view --web`.
    - On another system, put the Chrome command of that system in `GH_BROWSER`.
    - If the page does not open, give the user the URL and say that the page did not open.
13. If the project is not on GitHub, or `gh` is not installed, use the tool of the project, and open the page of the pull request in Chrome. If there is no tool, give the user the title and the body, and say that you opened no pull request.

## The gate

Ceiba checks this playbook. After you edit a code file, Ceiba refuses the end of your turn until a test command of the project has passed after your last edit. A shell command that writes files is also an edit: a redirect, `tee`, `cp`, `mv`, `sed -i`, `perl -i`, `patch` or `git apply`. A formatter, such as `cargo fmt`, is not. Documents (`*.md`, `docs/**`), other files such as HTML, YAML, a Makefile or a shell script, and files outside the session folder do not count. The refusal names the last edit.

- Run the test command as the last command of its shell call. Put no pipe, `;` or `||` after it. A pipe hides the exit status of the test command.
- `&&` before the test command is fine: `cd <dir> && <test command>`. A pipe is fine after `set -o pipefail`. `bash -c '<test command>'` counts too.
- After an edit of a Terraform file (`*.tf`, `*.tfvars`), Ceiba also waits for `terraform fmt` or `terraform validate` to pass. The refusal names the command.
- Ceiba knows common test commands, such as `cargo test`, `pytest`, `go test`, `npm test`, `make test`, `swift test` and `xcodebuild test`. The user can add a test command to a pack.
- If the project has no test command, or Ceiba does not count the command you ran, tell the user and stop. Do not claim a pass, and do not open the pull request.

Ceiba also notes the page: the `browser` stage is met when `gh pr view --web` passed. This stage refuses nothing. The rules view shows whether it has proof.

Report: the URL of the pull request, whether its page opened in Chrome, its title, the test command with its result, and what the pull request does not cover.
