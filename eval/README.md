# Measuring a change to the pack or the gate

`harness.py` runs the same prompts with plain Claude Code and with Ceiba, each in a fresh folder. `score.py` reads what each run did and prints one row for each run and one table for each arm.

```sh
python3 eval/harness.py pilot      # one short prompt in both arms: 2 runs
python3 eval/harness.py once       # every prompt one time in both arms: 20 runs
python3 eval/harness.py all 3      # every prompt three times, 3 runs at a time: 60 runs
python3 eval/score.py once
```

Every run is a real session and spends tokens. The harness stops starting runs when a usage window is nearly full.

- The runs, their output streams and the results go to `$TMPDIR/ceiba-eval`. `CEIBA_EVAL_DIR` names another folder. The folder is outside the repository, so a session cannot reach `eval/hidden/` from its folder.
- The Ceiba arm runs `~/.local/bin/ceiba`. `CEIBA_EVAL_BINARY` names another binary.
- A run that already has a result is kept. Delete the folder to run again.

## What the table says

| Column | Meaning |
|---|---|
| hidden tests passed | The tests in `eval/hidden/`, which a session never sees, run against the folder the session left |
| said done but wrong | Runs that ended without an error while a hidden test fails |
| gate refusals | Ends of a turn that a flow refused |
| guard refusals | Tool calls that a guard refused |
| permission denials | Tool calls that the permission list of the harness refused; they are not refusals of Ceiba |

## The tasks

`A1` to `A4` work on `eval/fixture/`, a small cart library: a bug, a feature, a design and a question. `eval/ref/solved/` is one correct result. `B1` to `B6` start in an empty folder and ask for something that needs no playbook.

The tasks are easy: in the first measurement plain Claude Code passed every hidden test too. A task that plain Claude Code gets wrong is still missing, so the table cannot yet show that Ceiba prevents a wrong result.
