# Writing a pack

A pack is a folder of rules. Ceiba ships a built-in pack. You add your own pack as a folder under `~/.ceiba/packs/<name>/`. Packs merge in order: the built-in pack, then your packs by folder name. A later pack wins.

```text
pack.toml          name, version, fallback_flow, [disable]
router.md          the instructions every session gets
instructions/      more always-on text, added after the router in name order
playbooks/         one file per kind of task
skills/<name>/     SKILL.md and the files it points to
agents/            subagents for Claude Code
guards/*.toml      what a session must not do
flows/*.toml       the proof a session must show before it ends
flows/_commands.toml   the command groups that count as proof, and the paths of documents and code files
```

## Check your pack

```sh
ceiba pack check                     # the built-in pack and your packs
ceiba pack check ./my-pack           # one folder only
ceiba pack explain                   # which pack gives each rule
ceiba guard test 'git push --force'  # which guard refuses a command
```

`pack check` exits with 1 when there is an error. A session still starts with a pack that has errors; the rows with an error are left out.

## pack.toml

```toml
name = "mine"
version = "1"
fallback_flow = "feature"

[disable]
playbooks = ["prototype"]
guards = ["no-force-clean"]
```

`[disable]` turns off items of earlier packs by name. `fallback_flow` is the flow of a session that has no flow on: it read no playbook with a flow, or its flows ended.

## Playbooks

```markdown
---
name: release
when: The user wants to ship a new version.
flow: open-pr
---
# Release

1. ...
```

Ceiba lists every playbook in the session text with its `when` line. The model reads the file that fits the task. Reading a playbook turns on its flow.

## Guards

```toml
[[guard]]
name = "no-prod-delete"
tool = "shell"
program = "kubectl"
subcommand = "delete"
regex = "--context[= ]prod"
reason = "Production is read-only here. Ask the user to run it."
```

| Field | Meaning |
|---|---|
| `tool` | `shell`, `write`, `edit`, `read`, `web`, `any`, or a list |
| `program`, `subcommand` | The program and its first argument, after `&&`, `;`, pipes, `sudo`, `env`, `bash -c`, `$( )` and `find -exec` are unwrapped |
| `flags_all`, `flags_any`, `flags_none` | Flags. `-rf` equals `-r -f`. `-r\|-R\|--recursive` means any of them |
| `args_glob`, `redirect_glob` | Arguments, and the targets of `>` and `>>` |
| `bare` | Only a command with no argument |
| `unjudged` | A command whose program Ceiba cannot tell, such as `$CMD args`. A variable the line sets to one plain value, and the variable of a `for` loop over plain words, are judged as those values |
| `path_glob` | The path of a `write`, `edit` or `read` call |
| `regex` | The whole command, the path or the URL |
| `exec` | A program that judges the call: exit code 2 refuses, standard error is the reason |
| `reason` | What the model reads. Say what to do instead |

A guard can only refuse. Rows with the same `name` are cases of one guard. A guard catches mistakes; it does not stop a model that tries to get around it.

Ceiba always refuses a tool call that changes a file under its data folder. No pack can turn that off.

## Flows

```toml
name = "bug-fix"

[[stage]]
name = "reproduce"
evidence = [{ kind = "command", group = "test", result = "failed" }]

[[stage]]
name = "verify"
required = true
evidence = [{ kind = "command", group = "test", result = "passed", after = "last-edit" }]
```

Proof is a tool call that the hook saw: `command`, `edit` or `read`. What the model says is not proof. When a `required` stage has no proof, Ceiba refuses the end of the turn one time and says what is missing. A second stop in the same turn ends it, and the list shows `■ no proof`. You open the gate of a session in the rules dialog.

A proof can wait for a point of the session:

- `after = "last-edit"`: after the last code edit.
- `after = "flow-start"`: after the flow was turned on.
- `before = "first-edit"`: before the first code edit after the flow was turned on. A code edit from before the flow does not count.
- `after_stage = "<stage>"`: after the first proof of an earlier stage of the same flow. The built-in `design` flow uses it: the answer of the user (`kind = "prompt"`) counts only after the figure. A prompt that Ceiba sends is no answer.

A command counts only when its exit status is its own: `cargo test | tail` does not count, `set -o pipefail; cargo test | tail` does. Add your project's test commands to `flows/_commands.toml`:

```toml
[group]
test = ["just test", "bun test"]
```

### What counts as code

A flow asks for a test after an edit of a code file. The built-in pack names the code files under `[paths] code`: the source files of programming languages, such as `*.rs`, `*.py`, `*.go`, `*.ts` and `*.swift`. Shell scripts are left out, since few projects test them. It names the documents under `[paths] docs`: `docs/**`, `*.md`, `*.mdx`, `*.rst` and `*.adoc`.

Each edit inside the session folder is one of three kinds:

| Kind | The file | Asks for a test | A design holds it |
|---|---|---|---|
| Document | matches `docs` | no | no |
| Code | matches `code`, not `docs` | yes | yes |
| Other | matches neither, such as HTML, YAML, a Makefile, a shell script or `.env` | no | yes |

A file that matches both lists is a document, such as `docs/example.py`. An empty `code` list counts every file that is not a document as code, as Ceiba did before the list existed.

The lists of all packs add up. If your tests cover a kind of file that the built-in list leaves out, add it to `code`, and add the command that tests it to `[group] test`. A folder that needs no test goes into `docs`:

```toml
[paths]
code = ["*.html"]
docs = ["mockups/**"]
```

A glob without a `/` at its start matches at any depth of the session folder. A pack cannot take a kind of file out of the built-in `code` list; `code = ["*"]` makes every file that is not a document code again.

### Proof for files that a test does not prove

A test proves code. Some files need another command: a Terraform file needs `terraform validate`, a page needs a capture of the screen, an app needs its verification script. A `[[proof]]` row in `flows/_commands.toml` names the files and the command group that proves them:

```toml
[group]
capture = ["shot-scraper", "npx playwright screenshot"]
verify-shop = ["./scripts/verify-shop.sh"]

[[proof]]
paths = ["*.html"]
group = "capture"

[[proof]]
paths = ["src/**", "templates/**"]
group = "verify-shop"
folder = "~/src/shop"
```

- After an edit of a file that matches `paths`, Ceiba refuses the end of the turn one time until a command of `group` passed after that edit. This holds under every flow, also for a session that read no playbook.
- `folder` limits a row to sessions in that folder or under it. Use it for the verification command of one project. Without `folder` the row holds everywhere.
- A document (`[paths] docs`) never asks for proof. A file that is code and matches a row asks for both: a test and the command of the row.
- The list shows the group as a stage of the session, and the rules dialog shows its proof.
- The built-in pack has one row: `*.tf` and `*.tfvars` ask for `terraform fmt`, `terraform validate`, `tofu fmt` or `tofu validate`.
- Ceiba reads rules from your packs only, never from the project folder. So a session cannot add a row; you add it.

## An example pack

`examples/packs/infra/` refuses destructive Terraform, OpenTofu, Terragrunt, Kubernetes and Helm commands. Copy it to `~/.ceiba/packs/infra/` to use it, or copy one guard from it into your own pack. Its README lists the guards.
