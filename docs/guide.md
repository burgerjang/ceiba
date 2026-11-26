# Using Ceiba

Ceiba runs Claude Code and Codex sessions in one terminal. Every session that Ceiba starts gets the rules of your packs.

## Install

```sh
curl -fsSL https://raw.githubusercontent.com/burgerjang/ceiba/main/install.sh | bash
```

The script downloads a release for macOS arm64 or Linux x86_64 and checks its SHA-256. On another machine it builds from source with `cargo`.

## Start

1. Run `ceiba` in a project folder. The first time, Ceiba shows the CLIs, logins, rules and usage it found. Choose the folder to open with the arrow keys and `enter`. The list then shows the sessions of Claude Code and Codex.
2. Press `n` to start a session. `tab` moves between the CLI, the account, the folder, the permission, the label, the branch and the first prompt; `←` `→` pick a choice. `enter` starts the session from any field.
   - Folder: the session starts in your home folder (`home`) unless you pick another one. Press `space` on the Folder line to open the folder tree. You can also paste a folder there.
   - Branch: a name starts the session in a git worktree of its own, `<repository>/.worktree/<branch>`. Leave it empty to work in the folder itself.
   - Prompt: text here is the first prompt of the session.
3. Work in the session. Every key goes to the CLI, except the few keys in "A session" below.
4. Press `ctrl-x` to go back to the list. The session keeps running. Press `ctrl-x` on the list to go back to it.

The first time Codex runs Ceiba's hooks, it asks you to review them. Choose `Trust all and continue`. Until you do, the rules do not run in that Codex session, and the line under the pane says `rules not running`.

The keys work with a Korean input source too. `ㅜ` opens a new session like `n`. Text fields keep the letters you type.

## The list

The open panes come first, in the `open N panes` block. They have the same numbers and order as the navigator. The head line of the block ends with `ctrl-x panes`.

- Each open pane takes two rows. A blank row comes after them.
- The first row has the pane number in `#` and the table columns. STATE uses the pane's words:
  - `⠋ working 1m 56s`: the pane works. The spinner turns and the time counts while Motion is on.
  - `! needs you`: the CLI asks for approval. A new request blinks. The cursor on the row does not stop the blink. Focus the pane to stop it; the mark then stays reversed.
  - `■ limit · resets 13:10`: a usage limit stopped the last turn.
  - `○ ready · reset 13:10`: the limit has reset.
  - `✓ done 3m ago`: every required stage has proof.
  - `○ idle`: the pane waits for a prompt.
- The second row says what the pane does now or why it stopped:
  - `Bash cargo test --all`: the tool call the pane runs now, from its `PreToolUse` hook.
  - `asks Bash git push origin refund-retry`: what the CLI asks to approve.
  - `You've hit your 5-hour limit · work at 100% · resets in 2h 25m`.
  - `limit reset 13:10 · type a prompt to go on`.
  - `✓ verify cargo test --all 10:57 · passed`: the newest proof.
  - `· in payments` at the end: the topic of the session.
- A new pane is in the block before its CLI writes the session file. Press `enter` on its row to go to the pane.
- The block shows every open pane, also a pane whose folder is not the folder of the list (`d`). So its number stays the navigator's number.
- Rows move only when you open or close a pane. A state change does not move a row.
- After `ctrl-x` from the panes, the cursor is on the row of the pane you left.

The top line shows the navigator's counts at the right: `⠋ 1 running · ! 1 needs you · ■ 1 limit`. If nothing works, waits or stopped on a limit, it shows `3 open`.

Under the open block come the topics, then `recent` and `older`. An open session is not under its topic; the topic head line says `1 open ↑`. A closed session shows the stage of its saved flow, such as `feature › done`. Its STATE is `✓ done` if every required stage has proof, `■ no proof` if its last turn ended without proof, otherwise `·`. A red ACCOUNT means the provider blocked that login.

| Key | What it does |
|---|---|
| `↑` `↓`, `k` `j` | Move |
| `PageUp` `PageDown`, `[` `]` | Move one page |
| `→` or `l`, `←` | On a topic: unfold it and step in; fold it and step out |
| `enter` | Open the session. On a topic header, fold or unfold it. A session that another Ceiba window holds open needs a second `enter` |
| `v` | Select several sessions: `space` marks, `enter` opens them all, `t` puts them all in a topic, `s` sends them all a saved prompt, `esc` cancels |
| `n` | New session |
| `/` | Find by title, label, folder or id, archived and old sessions too. `↑` `↓` pick a result; `enter` opens it and brings an archived one back |
| `p` | Rules of the session and why each decision happened: how the flow started, the proof of each stage, the gate, and for each refused call the part that decided it and the pack file and line of the rule. `w` opens the gate; `e` opens the pack folder. See "Why a rule decided" below |
| `r` | Measure the tokens of the session |
| `u` | Accounts and usage: add a login, rename it, see its limits. See below |
| `ctrl-r` | Read the usage of every account now, unless the usage API asked Ceiba to wait |
| `t` | Pick a topic for the session: `↑` `↓` choose a topic, no topic or a new one (typing starts a new name), `space` turns context sync on or off, `enter` applies. On a topic header: context sync on or off, sync now, rename, remove |
| `h` | Hand the session off to the other CLI |
| `e` | Label |
| `i` | Mark as in progress. The title gets a purple `◆` |
| `c` | Send the catch-up prompt to the open session |
| `f` | Open the session again on the rules of now, when it shows `rules changed` |
| `g` | On a session that a usage limit stopped: Ceiba sends the continue prompt when the limit resets. Press `g` again to take that back |
| `s` | Send a saved prompt to the open session. Each `<name>.md` file in `~/.ceiba/prompts/` is one saved prompt |
| `d` | Change the working folder. Empty shows every folder |
| `x` | Close the pane and archive the session. The transcript stays |
| `a` | Show archived sessions |
| `o` | Screen settings: where the pane list stands, the pane style, motion, blink and how Ceiba calls you. See "Screen settings" below |
| `ctrl-x` | Back to the open sessions |
| `?` | All keys |
| `q` | Quit. Open sessions end |

A row with a red `⚠` is a session that asks for nothing (`bypassPermissions` or Codex `full access`). In such a session the guards are the only check. A row with `rules error` in STAGE had a hook that failed; `~/.ceiba/logs/hook.log` says why. See "When the hook fails".

The TOKENS column counts input and output tokens without the ones read back from the prompt cache. It says `not measured` until you measure it. Ceiba measures the sessions that are open. Press `r` on a row to measure that session.

## Accounts and usage

| Key | What it does |
|---|---|
| `↑` `↓`, `k` `j` | Move |
| `enter` | New session on this login |
| `a` | Add a login: choose the CLI and type a name. Any name works, such as `example.ai`; empty takes the next `<cli>-<n>`. Ceiba makes a new home and opens a pane to sign in. `esc` goes back |
| `ctrl-r` | Read the limits again |
| `r` | Rename the login, the one on this machine too. Any name works. Its folder does not move |
| `w` | Make it the login new sessions start on |
| `f` | Bind the login to the folder of the list: new sessions in that folder, and in the folders under it, start on it. The new-session form takes it when you pick that folder. Press `f` again to take it off. The row says `new sessions in this folder`. The binding follows a rename and goes when you forget the login |
| `d` | Turn the login off or on. New sessions do not use a login that is off |
| `v` | Check which login the folder holds. Press `v` again to bind it |
| `l` | Log in again |
| `x` `x` | Forget the login: press `x` twice. Its folder stays on disk |
| `q`, `esc` | Close |

Ceiba reads the limits every five minutes. Every Ceiba window shares one reading in `~/.ceiba/cache/usage.json`, so a second window does not ask again.

- If the usage API answers with a rate limit, Ceiba waits twice as long before the next reading, up to fifteen minutes. `ctrl-r` does not skip that wait.
- If a reading fails with a rate limit or no answer, the row keeps the last good bars and ends with `read HH:MM` and the reason. A window that reset since then shows no bar.

## A session

Every open session shows at once: up to three side by side, then two rows up to six, then a near-square grid. The pane with the keys has a blue rule under its head line.

The navigator lists the open panes in a column of 28 cells on the right. Each pane takes two rows:

1. `▸` on the pane with the keys, its number, its state symbol (a spinner while it works) and its title.
2. What it does now: `claude · working 1m 12s`, `needs you · git push`, `idle · claude · work`, `limit · resets 13:10`, `ready · reset 13:10` or `done 3m ago · <flow>`.

A pane that works or waits for you has a bar `▌` in its state color at the left edge. The bottom of the navigator counts the panes that run, wait for you or stopped on a limit: `⠋ 1 running`, `! 1 needs you`, `■ 1 limit`. A screen narrower than 100 columns shows the panes in the top line instead.

Under the panes, above the keys, the session screen shows the usage of every account: the same rows as at the bottom of the list. A screen too short for them gives the rows to the panes.

The head line of a pane says `working 1m 12s` while the pane works, `! needs you` while it waits for you, and `limit · resets 13:10` after a usage limit stopped it. Otherwise it shows the CLI, the account and the permission.

`needs you` blinks until you look at that pane: it changes between a yellow background and yellow text twice a second. After you looked, it stays on the yellow background. A new request on that pane blinks again. With motion off it never blinks.

| Key | What it does |
|---|---|
| `ctrl-x` | Back to the list |
| `tab`, `shift-tab`, `ctrl-w` | Next or previous pane, when two or more are open. With one pane, `tab` goes to the CLI |
| `ctrl-z` | One pane, or back to every pane |
| `ctrl-q` | Close the pane. The CLI stops; the session stays in the list and you can resume it |
| `ctrl-y` | Copy the link on the screen. Several links open a picker: `enter` copies one, `a` copies all |
| `shift-PageUp` `shift-PageDown` | Scroll the pane |

## Screen settings

Press `o` on the list. `↑` `↓` or `tab` move between the rows; `←` `→` pick a choice; `enter` saves; `esc` closes without saving.

| Row | Choices | Default |
|---|---|---|
| Navigator | `right`, `left`, `top`: where the list of open panes stands. `top` is the tab line | `right` |
| Pane | `R3`: a rail down the left edge in the state color, thick while the pane works or waits. `N2`: a bright segment runs along the rule under the head line of a working pane; the rule is yellow while it waits and red on a limit. `N1`: a faint background tint of a working or waiting pane. The list follows it: `R3` puts the rail left of each open pane's rows, `N1` tints them, `N2` runs the segment along the `open` rule | `R3` |
| Motion | `on`, `off`. Off stops the spinner (`●` shows), the moving segment and the blink, and the time shows whole minutes. It applies to the panes and to the list | `on` |
| Blink | `reverse`, `fade`, `none`: how `needs you` blinks. `fade` hides and shows the text; `none` keeps it on the yellow background | `reverse` |
| Notify | `bell`, `system`, `off`: how Ceiba calls you when a pane you do not look at starts to need you, stops without proof, finishes its turn, or gets its limit back. `bell` rings the terminal bell; `system` sends a notification of the terminal program (OSC 9), which not every terminal shows | `bell` |

Ceiba saves them in `~/.ceiba/settings.toml`. A change of the navigator or the pane style resizes the panes once, so each CLI draws its screen again.

## States

| Symbol | State |
|---|---|
| `●` | working. With motion on, a spinner turns instead |
| `!` | needs you: the CLI asks for approval |
| `■` | no proof: the session ended its last turn without the proof its flow asks for. The next prompt clears it |
| `■` | limit (red): a usage limit stopped the last turn. It says when the limit resets; `auto` means that Claude Code continues by itself after the reset. It does not blink |
| `○` | ready (green): the usage limit has reset. Send a prompt to go on, or press `g` on the row while the limit holds and Ceiba sends the continue prompt at the reset |
| `○` | idle |
| `✓` | done: every required stage of its flows has proof |
| `·` | not open in this Ceiba. The list shows only `·` in STATE |

### How Ceiba knows a limit

- Claude Code ends a turn on a usage limit with the `StopFailure` hook. Ceiba reads the reset time and the auto-continue notice from the end of the transcript. The `Notification` hook says when Claude Code continues after the reset.
- A session that started before Ceiba attached these two hooks still shows the limit: Ceiba reads the end of its transcript.
- Codex writes `usage_limit_exceeded` at the end of the turn in its rollout. Ceiba reads it and the reset time of the full window.
- If the session does not continue by itself, the state turns to ready at the reset time.
- If Claude Code continues by itself, the state stays `limit · auto` after the reset. It turns to working when Claude Code says it continues. With no such notice, it turns to ready 15 minutes after the reset.
- While the usage reading still shows the window at 100%, the state stays limit.
- A `rate_limit` stop without the usage-limit record or a limit message is not a limit. The pane turns idle.
- A usage reading at 100% alone does not make a limit. A turn can go on at 100%.

## Flows

A session turns a flow on when it reads a playbook: with the Read tool, or with `cat`, `head`, `tail`, `less`, `more`, `bat`, `nl`, `awk` or a `sed` that does not edit the file. A second playbook in the same turn adds its flow; every flow it turned on must be met. A session with no flow on gets the `edit-check` flow: it read no playbook, it read only playbooks without a flow, such as `investigate` and `prototype`, or its flows ended.

- A flow ends at the start of a turn when every stage of it has proof. A stage that wants a test after the last edit counts only when a code edit came after the flow started. A read of its playbook turns the flow on again.
- A playbook read in a later turn ends the flows that only earlier turns started or read the playbook of, since it starts new work. The flow of that playbook stays, and so does a flow that waits for an answer from the user.
- A flow that never gets its proof stays on until a later turn reads a playbook. Example: `pr-followup` when `gh pr checks` cannot pass. You can open its gate in the rules dialog.
- If a flow name in the state is in no pack any more, the `edit-check` flow applies in its place.

- After an edit of a code file, Ceiba refuses the end of the turn one time until a test command passes. The refusal names the last edit.
- Only an edit of a code file asks for a test: a source file inside the session folder, such as `*.rs`, `*.py`, `*.ts` or `*.swift`. Documents (`*.md`, `docs/**`), other files such as HTML, YAML, a Makefile, a shell script or `.env`, and files outside the session folder ask for none.
- A stage that wants a read with `path_glob = ["docs/**"]` counts a read of `docs/…` anywhere inside the session folder. A glob that starts with `/` matches the full path, also outside the session folder. The pack sets the document paths in `flows/_commands.toml` under `[paths] docs`.
- The `design` flow refuses edits of every file that is not a document until the user answers after the figure. An answer before the figure does not count. A prompt that Ceiba sends, such as a verdict, a continue or a catch-up, is no answer. The first answer after the figure ends the flow, also an answer that asks for changes. Documents can be written.
- After an edit of a Terraform file (`*.tf`, `*.tfvars`), Ceiba refuses the end of the turn one time until `terraform fmt`, `terraform validate`, `tofu fmt` or `tofu validate` passed. Your pack can name other files and their commands, also for one project folder only. See "Proof for files that a test does not prove" in [Writing a pack](packs.md).
- Before the first code edit of a turn, the session writes one line that starts with `Goal:` and says the goal in its own words. If the turn has no such line, Ceiba asks for it one time and says what to write. On Codex it refuses the first code edit. On Claude Code the edit runs, and Ceiba refuses the next tool call or the end of the turn, because Claude Code writes its transcript after the hook ran. Documents, other files, files outside the session folder and a session whose gate you opened are not checked. The line is not proof of a stage. The list shows the newest line on a third row under the open pane, with its turn: `Goal limit payment retries to 3 · turn 2`. Compare it with what you asked for; Ceiba does not check what the line says.
- A shell command that writes files is an edit: a redirect, `tee`, `cp`, `mv`, `sed -i`, `perl -i`, `patch` and `git apply`. `cp` and `mv` write the last path, or the files inside it when it is a folder. A `sed -i` under `xargs` edits files that the line does not name, and Ceiba counts it as a code edit. A formatter, such as `cargo fmt`, is no edit.
- A flow follows `cd <folder> &&`: after `cd web && npm test > out.txt` the file counts as `web/out.txt`. A `cd` that ends with `;` does not move the next command.
- A write to a path that names a variable the line does not set to a plain value, such as `$TMP/out.html`, is not an edit. Press `p`: the rules dialog shows it under `Unplaced`.
- If your tests cover a kind of file that the built-in list leaves out, such as `*.html` in a web project, add it to `[paths] code` of your pack. A folder that needs no test goes into `[paths] docs`. See [Writing a pack](packs.md).
- A test inside `bash -c '…'` counts. A pipe after a test hides its result, unless `set -o pipefail` comes first.
- On Codex, no live run has shown that a refused end of turn makes Codex go on. The rules dialog says `not checked on Codex`.

## Several pull requests in order

When the folder is a GitHub repository and `gh` is logged in, the list starts with your open pull requests, in the order they can merge. A pull request that is based on another one stands right under it.

- `✓ verified · codex`: a verifier ran the proof again on the commit the pull request has now.
- `verdict cleared`: the branch changed after the verdict, for example by a rebase. Open a pull request from its session again to get a new verdict.
- `waiting for #412`: the pull request it is based on is not verified yet.
- `ready to merge`: verified, its checks pass, and it is based on the main branch. You merge; Ceiba never does.
- `enter` opens the session that made the pull request. The block is read again every minute.

## A session that ends on your condition

The new-session form (`n`) has two fields for work you do not watch.

- **Finish.** A command that must pass before the session ends, such as `make check`. After the session edits a file that is not a document, Ceiba refuses the end of its turn until that command passed after the last edit. The list shows the stage `finish`.
- **Keep going.** Press space on the field. Ceiba then refuses the end of a turn without proof up to 5 times, within 2 hours, and each refusal makes the session go on. The STATE column shows `↻ 2/5`. When the tries or the time are used up, the row says `■ stopped ↻ 5/5`; `p` and `y` show what is missing.
- A session that keeps going does not use the `design` flow: that flow waits for your answer, and no one is there to give it.
- Both fields belong to the session: a pane that opens the session again keeps them.

## A second CLI checks before a pull request

When a session that edited code opens a pull request with `gh pr create`, Ceiba refuses the command one time and starts a verifier: a session of the other CLI in the same folder. The verifier changes no code file. It runs the commands that passed for the session again. A command that ran after `cd <folder> &&` runs in that folder again.

- The verdict is what the hook saw the verifier run: passed when a command of every needed group passed. What the verifier writes does not count.
- When the verifier ends, Ceiba types the verdict into the pane of the session, and the session goes on.
- The list shows `✓ verified · codex` or `✗ not verified · codex` in the STATE column. `p` shows the `Verifier` row with the commands.
- A code edit after the verdict ends it. The next `gh pr create` asks for a verifier again.
- The verifier starts with the first login of the other CLI and the permission `CLI default`, so it can ask you to approve its commands. Its pane says `needs you` then.
- With no login for the other CLI, Ceiba says so and nothing verifies.

## The same refusal again

Press `m` in the list to see the refusals of all sessions together, counted by rule. A rule that refused 2 times or more in a week is worth a look: either sessions keep making the same mistake, which a guard, a lint or a test command can catch earlier, or the rule refuses work that is fine, and the rule is what to fix. `w` shows all sessions instead of the last 7 days. `enter` goes to the newest session of the rule; `p` there shows what decided the refusal.

## What a session did

Press `y` on a session to see its evidence in one dialog.

- **Did.** The files it edited, newest first, with how often and when. A document and a file that asks for no test say so.
- **Passed.** The commands of a command group that passed, such as `✓ cargo test --all  10:57 · after the last edit`. A run before the last edit does not prove the last edit. If the newest run failed, a red line says so.
- **A new test.** `! a test file was edited in the turn of this pass` means the session changed a test in the same turn. Look at that test before you trust the pass.
- **Output.** The last line the newest passing command printed.
- **Refused.** How many calls and stops Ceiba refused, and the newest one.

All of it comes from what the hook saw. Nothing in the dialog is text that the model wrote.

## Why a rule decided

Press `p` on a session to see why each decision happened.

- **Flow.** The first line says how the flow started: the turn, the time, the playbook, and the first 80 characters of the prompt. The fallback flow and the first code edit can also start a flow.
- **Stages.** Each stage shows its proof: `✓ verify  cargo test --all  09:12  passed, after the last edit`. A test that ran before the last edit is not the proof of `verify`.
- **Gate.** After a refused stop, the next lines say what proof was missing and where the stage is defined, such as `from ceiba flows/bug-fix.toml:11 stage verify`.
- **Goal.** The goal lines of the newest three turns, newest first. `Goal check` under the gate says how often Ceiba asked for a goal line, and when and why it asked last, such as `asked once  10:42 · turn 1 had no Goal line before the first code edit`.
- **Guards.** The three newest refused calls each show the part that decided the refusal, such as `matched > ../out.html`, and the guard's pack file and line, such as `from linkshelf guards/outside.toml:1 guard no-write-outside`.

A narrow terminal cuts the long lines with `…`.

## When the hook fails

- An event that Ceiba does not handle goes on. `~/.ceiba/logs/hook.log` gets one line, and the pane gets no mark. A CLI update that adds events breaks nothing.
- If the hook cannot check a tool call (`PreToolUse`), it blocks the call, the same way a guard blocks it. The reason says `Ceiba could not check this call: <error>. Fix the rules or restart the pane.`
  - This happens with bad input, an empty or relative `CEIBA_RULES`, a missing or broken rules snapshot, or a panic.
  - It also happens when an `exec` guard cannot start, ends with an exit code other than 0 or 2, or runs out of time.
  - It also happens when the check takes more than 20 seconds in all. The flow lock waits at most 10 seconds of that.
- If any other event fails, the session goes on.
- If `flow.json` is missing, does not parse, or was changed outside Ceiba, Ceiba restores the last state it wrote from `flow.good.json`. Ceiba keeps the changed file as `flow.json.outside-<time>` or `flow.json.broken-<time>`. If there is no copy, Ceiba starts a new flow state. A tool call that comes next is blocked once. The gate then refuses the end of each turn until you press `p`, then `w`.
- An allowed call is not blocked when a file cannot be written or the status lock is busy. With a full disk, a command that frees space still runs.
- In all these cases the pane shows `rules error` in red, in its head line, in the navigator and in the list. Press `p` to read the message. The mark stays until a later event of that pane reads the same input without an error.
- If the hook binary is gone, or it ends with a code other than 0 or 2 (for example, the system kills it), a tool call is blocked and every other event goes on. This holds for sessions that Ceiba started with this version.

Guards and gates are guardrails for a model that cooperates. They are not a sandbox: a model that runs a shell as you can change any file you can. So Ceiba checks its own state and refuses when the state changed outside Ceiba. It does not trust the changed state.
- Ceiba gives each hook 30 seconds, in Claude Code and in Codex. If a hook runs longer, the CLI stops it and goes on.

## One session without the screen

`ceiba run claude` or `ceiba run codex` starts one session in this terminal with the rules attached. Arguments after `--` go to the CLI.

```sh
ceiba run claude -- --model sonnet
ceiba run codex --print-command
```

## Codex hooks

Codex runs a hook only after you approve it. The first time a Codex session starts, open `/hooks` in Codex and approve the Ceiba hooks. The hook command stays the same across Ceiba updates, so you approve it once.

To skip the review, start Ceiba with `CEIBA_CODEX_HOOK_TRUST=bypass`. Ceiba then adds `--dangerously-bypass-hook-trust` to every Codex launch. That flag also runs other hooks you have not reviewed, so use it only when you trust every hook in your Codex settings.

## Data

Ceiba keeps its data in `~/.ceiba`. Set `CEIBA_HOME` to use another folder. Nothing in it is sent anywhere. The screen settings are in `~/.ceiba/settings.toml`, and so is `home`, the folder new sessions start in.

## The folder tree

The Folder line of the new-session form opens it with `space`. It starts from `home` and shows the five folders where sessions started last at the top.

| Key | What it does |
|---|---|
| `↑` `↓` | Move |
| `→` | Open the folder. On an open folder, go to its first folder |
| `←` | Close the folder, or go to its parent. On the first row, go one folder up |
| `enter` | Pick the folder and go back to the form. On `… N more`, start a filter |
| `/` | Filter the folders of the folder under the cursor. Type part of a name; `esc` clears it |
| `~` | Make the folder your `home`: new sessions start there and the tree starts there. Press `~` on it again to go back to `~` |
| `esc` | Back to the form, with nothing picked |

The tree reads a folder only when you open it and shows at most eight folders of it. Dot folders, `node_modules` and `target` do not show. A git repository shows its branch.

Each launch writes its rules to `~/.ceiba/cache/rules/<hash>/`. When a pack changes, a running session takes the new rules at its next prompt; until then its pane says `rules pending`. A session that shows `rules changed` needs `f` in the list. Ceiba removes a rules folder when no running pane uses it and it is older than ten minutes.

`~/.ceiba/prompts/` holds the prompts Ceiba types for you: `catchup.md` for `c` and `continue.md` for `g`. `s` lists every `<name>.md` of the folder, these two as well. Edit a file to change what is sent.
