# Build the lever

Apply this to any work that is not trivial: edits, migrations, analyses and checks. Build the tool that does the work or proves it. Do not do the work by hand.

The bar is triviality, not repetition. Skip the tool only for a few obvious edits.

- Do the first unit by hand. Then build the tool. Prove the tool by running it again on that unit.
- Make the tool safe to run again.
- A deterministic tool beats many parallel agents. If you give work to subagents, write the recipe, the check and the limits as one file that they read and do not edit.
- The result of this principle is a file: a script, a codemod, a generator or a recipe. If the diff holds none, you did not apply it.
- Commit the tool when the work lasts longer than the session.
- Build the smallest script that does or proves the job. Do not build a framework.

A reviewer can run the tool again. A reviewer cannot run your hand edits again.
