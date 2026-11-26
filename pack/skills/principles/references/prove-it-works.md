# Prove it works

Apply this after you finish a task and before you say that it is done.

Check the real thing directly. Run the feature, read the actual value or inspect the diff.

- A proxy does not count: a file time, a self-report, a cached output, "it compiles".
- If a check fails, suspect the way you observed before you suspect the system.
- Script the check when you can. A script that runs the comparison again beats a one-time look.
- Show the command and its output to the user.
- Commit the script only when someone must audit the result later.
