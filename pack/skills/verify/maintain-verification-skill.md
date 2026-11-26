# Maintain a verification skill

Use this file for a periodic pass over the verification skill of a project and its feature map. `skills/verify/create-verification-skill.md` describes that skill. A feature map goes stale when the app changes. The unit of work is the feature: cover every feature file from source, and drive every feature live.

## Outcome

End with one outcome and say which one.

- **clean**: every feature got source coverage and live coverage, and nothing needs a change. Create no branch and no pull request.
- **changed**: proven corrections to the documents, the driver scripts or the map are ready. They ship in one pull request when the user asked for one.
- **blocked**: coverage could not finish, or a proven fix could not ship safely. Say exactly what blocked it.

## Edit scope

Edit only the folder of the verification skill. Never edit product code in this pass. If the map describes behaviour that the app no longer has, either the map is stale or the product regressed. Fix a stale map. Report a regression.

## Pass

1. Find the verification skill: a project skill with launch and drive sections and a feature map. For Claude Code, look in `.claude/skills/verify-*/`. If you find several, ask the user which one. If you find none, stop and point at `skills/verify/create-verification-skill.md`.
2. Fix the index. Read the README of the feature map and list the files next to it. Fix missing, extra, duplicate and dead entries.
3. Read the source for each feature file. If the session can start subagents, start one read-only subagent for each feature file, all at the same time. If not, do the same work yourself, one feature at a time.
4. Collect four things for each feature: a summary of how the feature works, its entry points in the source, likely drift with citations, and one recipe for a live check. A subagent never drives the app and never edits a file.
5. Reconcile. Merge recipes that overlap. Spot-check the cited drift. Look through recent changes for user-facing features that the map lacks. Require a source path before you call a feature missing.
6. Drive every feature live at least one time, even when the source looks clean. Do all the driving yourself. Follow the Launch section of the verification skill. Hold three rules for the whole pass:
   - Run the doctor check before the first drive and after each failed drive. If the doctor check cannot see the failure, reset or relaunch the app.
   - Evidence that you captured survives every cleanup. Check it at its named location.
   - Nothing that a drive started outlives its use. Clean up after a failed attempt too.
7. If you cannot reach a feature, record it as unreachable with the concrete prerequisite (sign-in, entitlement, OS, external state) and the route you tried. If the map omits that prerequisite, that is drift.
8. Triage each finding.
   - A wrong or missing description is drift. Fix it.
   - Working behaviour that the scripts cannot drive is a driver gap. Fix it, and drive the feature live again before the fix ships.
   - Broken app behaviour is a product gap. Record it for the user and keep it out of the pull request.
9. Ship or stop. For "changed", read every changed file again. If the user asked for a pull request, read `playbooks/open-pr.md` and follow it for one pull request. If not, report the changes and ask the user whether to open one. For "clean" or "blocked", open no pull request. Report the outcome and the coverage.

Keep short run notes (features covered, unreachable prerequisites, confirmed drift, outcome) in a scratch location. Do not commit the run notes.
