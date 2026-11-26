# Create a verification skill

Use this file when a project has no scripted way to prove that its app works. The result is a project skill named `verify-<app>`. The skill starts the real app, drives a feature the way a user does, and captures evidence. Write the skill for the next agent. That agent reads it cold, in the middle of a task, and has never seen the app.

Write the skill in the folder where the CLI of this session reads project skills. For Claude Code, that folder is `.claude/skills/verify-<app>/`. If you do not know the folder for another CLI, ask the user.

## 1. Interview the repository, not the user

Answer these questions from the code. Ask the user only what you cannot observe.

- **Surface.** What does a user touch: a web UI, a CLI, a desktop app, an API or a library? Pick the primary one and note the others.
- **Run.** How does the app start on this machine? Prefer the command that the repository documents. Note ports, environment variables, seed data and sign-in.
- **Drive.** How can an agent operate the app from a script? Use what the repository has first: browser test specs, `expect` scripts, endpoints that `curl` can call, a debug port. If it has nothing, use a browser driver for a web UI, a pseudo-terminal for a CLI, and plain HTTP for a service.
- **Observe.** What evidence can you capture: screenshots, terminal transcripts, response bodies, logs, exit codes, database state?
- **Isolate.** Can two instances run side by side? If not, say so in the skill. An agent must refuse to drive an instance that the user is using.

If the checkout does not build or start, fix that first or report it exactly. A skill written against a broken base teaches wrong steps.

## 2. Write the skill

Write `SKILL.md` with front matter: `name: verify-<app>`, and a `description` that names the app, the surface and when to use the skill. Write these sections from what the interview found. Leave no placeholder.

- **Launch.** The exact command that starts the app, and how to tell that the app is ready. Ready means usable from an empty data folder, with migrations and seed data done. Include the teardown.
- **Doctor.** One read-only check that answers "is this instance worth driving?": the process is up, the build is the right one, this run owns the port, the sign-in is valid.
- **Drive.** The real selectors and commands of this repository, not examples. Prefer stable handles (labels, data attributes, prompt strings, route paths) to coordinates and tab order.
- **Evidence.** What to capture and where it goes. Drive the real user path, not internal setters or test-only endpoints. Capture the action and the state that results. Check side effects: files written, rows inserted, messages sent. If the safe path is a dry run, observe what the dry run skips. Do not trust its name.
- **Cleanup.** How to stop what the run started. Never kill by process name. Cleanup never removes the evidence.
- **Helpers.** Each script that the skill ships is executable, and the skill shows how to call it.

## 3. Seed the feature map

1. Create `features/README.md` in the skill folder as the index.
2. Add one file for each of the top three to five features that a user sees. Find them in routes, commands, menus or documents.
3. Give each feature file four `##` headings: `Sub-features`, `How to get to it (user POV)`, `Driving it with <tool>`, `Gotchas`.
4. In each feature file, say what end state a user can observe that proves the feature works.
5. If the seed data lacks what a journey needs, the journey reports a failure. Write the reason under `Gotchas`. Never weaken a journey to make it pass.

## 4. Prove the skill before you hand it over

1. Run the instructions of the skill end to end one time: launch, doctor, drive one mapped feature, capture evidence, clean up.
2. After the cleanup, confirm that the evidence still exists at the named location.
3. Fix what fails. Run the cleanup after each failed attempt too.
4. If you proved the skill on a stand-in for the real target, list each setup step that the stand-in did and that the real target will not do. Those steps stay unverified.

A skill that was never run is a draft, not a result.

## 5. Tell the user how Ceiba can check it

Ceiba can ask for the command of the skill after every edit of the files it covers. A session cannot set this up: Ceiba reads rules only from the packs of the user, never from the project folder. So give the user the lines for `flows/_commands.toml` of their pack, with the real command and the real folder:

```toml
[group]
verify-<app> = ["<the command that runs the skill end to end>"]

[[proof]]
paths = ["<the files the skill proves, such as src/**>"]
group = "verify-<app>"
folder = "<the folder of the project>"
```

Say that the command must end with its own exit status: 0 when every journey passed.

## 6. Point at the upkeep

Tell the user that `skills/verify/maintain-verification-skill.md` keeps the feature map true as the app changes.
