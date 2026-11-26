# No comments

Use this file to check the comments that a diff adds. A comment that excuses a workaround marks code to fix. It is not prose to keep.

## Scope

- Look only at the lines that the diff adds. Use the files or the diff that the caller names. If the caller names none, use the current diff against the default branch, with the working tree.
- Leave the comments that were there before the diff.
- If you find a problem outside the scope, report it. Do not fix it.

## Steps

1. Run the comment check.
   - If the session has the `comment-sicko` subagent, start it and pass the scope. Do not restate its rules.
   - If not, read `agents/comment-sicko.md` and apply its rules yourself.
2. Inspect the report and the diff of the comment check. Reject these results:
   - an edit to application code,
   - an edit outside the scope,
   - a deleted comment that a keep rule protects,
   - a `MUST FIX` flag whose stated reason is not true.
3. If a claim such as "IMPORTANT" or "too risky" decides a case, trace the symbol or read its history with `skills/understand/why.md`. A kept comment needs proof that it describes something the project cannot change. If doubt remains, delete the comment.
4. If you rejected a result, revert the edits of the comment check and run the comment check one more time. Name the failure in the request. If you reject the second report too, report the comment check as open and stop.
5. Fix each accepted `MUST FIX` flag at its cause. Delete the dead path, drop the parameter or use the real API. Remove every workaround that the flag names. Never add a guard that hides the symptom: see `skills/principles/references/fix-root-causes.md`.
6. If a fix needs a new shape, follow `skills/design/architect.md` one time for all accepted flags. Then implement the smallest fix inside the scope.
7. If the cause is outside the scope, make the smallest fix inside the scope and report the rest as open.
8. Handle each constraint comment that the comment check listed, such as "do not remove", "do not change the wording" or "talk to X before you change this".
   - If the comment describes something the project cannot change, keep it.
   - If not, offer the cheapest check that enforces the constraint: a type, a runtime check, a test or a lint. The comment check edited code files, so run the test command of the project before you ask. Then wait for the user to approve.
   - If the user approves, add the check and delete the comment. If not, delete the comment and report the constraint as open.

## Report

Report the number of comments deleted, the comments restored, the reruns, the fixes, the checks offered, the checks added, the constraints with no check, and other open work.
