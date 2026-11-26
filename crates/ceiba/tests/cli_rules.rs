//! Runs the built binary: the pack and guard commands against the built-in pack and a broken pack.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

fn ceiba(home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_ceiba"))
        .args(args)
        .env("CEIBA_HOME", home)
        .env("HOME", home)
        .env_remove("CEIBA_STATE")
        .output()
        .expect("the binary runs")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn write(root: &Path, file: &str, text: &str) {
    let path = root.join(file);
    fs::create_dir_all(path.parent().expect("the file has a folder")).expect("folder");
    fs::write(path, text).expect("file");
}

#[test]
fn pack_check_unpacks_the_built_in_pack_and_finds_no_problem() {
    let home = tempfile::tempdir().expect("temp dir");
    let output = ceiba(home.path(), &["pack", "check"]);
    let text = stdout(&output);
    assert_eq!(output.status.code(), Some(0), "{text}");
    assert_eq!(text, "ceiba: no problem in 1 pack\n");
    let unpacked: Vec<_> = fs::read_dir(home.path().join("pack"))
        .expect("the pack folder is there")
        .flatten()
        .collect();
    assert_eq!(unpacked.len(), 1);
    assert!(unpacked[0].path().join("guards/git.toml").is_file());
    assert!(unpacked[0].path().join("playbooks/bug-fix.md").is_file());
}

#[test]
fn pack_check_finds_what_is_wrong_in_a_pack_and_passes_a_good_one() {
    let home = tempfile::tempdir().expect("temp dir");
    let good = home.path().join("good");
    write(&good, "pack.toml", "name = \"good\"\n");
    write(&good, "router.md", "# Router\n");
    let output = ceiba(home.path(), &["pack", "check", &good.to_string_lossy()]);
    assert_eq!(output.status.code(), Some(0), "{}", stdout(&output));
    assert_eq!(stdout(&output), "ceiba: no problem in 1 pack\n");
    let bad = home.path().join("bad");
    write(&bad, "pack.toml", "name = \"bad\"\nfalback_flow = \"x\"\n");
    write(
        &bad,
        "playbooks/fix.md",
        "---\nwhen: A bug.\nflow: ghost\n---\n",
    );
    write(&bad, "guards/g.toml", "[[guard]]\nname = \"allows\"\ntool = \"shell\"\nprogram = \"ls\"\ndecision = \"allow\"\nreason = \"x\"\n");
    write(&bad, "flows/f.toml", "[[stage]]\nname = \"verify\"\nrequired = true\nevidence = [{ kind = \"command\", group = \"nope\" }]\n");
    let output = ceiba(
        home.path(),
        &[
            "pack",
            "check",
            &good.to_string_lossy(),
            &bad.to_string_lossy(),
        ],
    );
    let text = stdout(&output);
    assert_eq!(output.status.code(), Some(1), "{text}");
    for line in [
        "error: bad pack.toml: line 2: unknown field `falback_flow`",
        "error: bad guards/g.toml: guard row 1 `allows`: `decision` is `allow`; a guard can only `deny`",
        "error: bad playbooks/fix.md: `flow: ghost` names a flow that no pack has",
        "error: bad flows/f.toml: stage `verify` asks for the command group `nope`",
        "ceiba: 4 errors and 1 warning in 2 packs",
    ] {
        assert!(text.contains(line), "missing `{line}` in\n{text}");
    }
}

#[test]
fn pack_explain_shows_the_user_pack_on_top_of_the_built_in_pack() {
    let home = tempfile::tempdir().expect("temp dir");
    let mine = home.path().join("packs/mine");
    write(
        &mine,
        "pack.toml",
        "name = \"mine\"\n\n[disable]\nguards = [\"no-force-clean\"]\n",
    );
    write(
        &mine,
        "flows/_commands.toml",
        "[group]\ntest = [\"just test\"]\n",
    );
    let output = ceiba(home.path(), &["pack", "explain"]);
    let text = stdout(&output);
    assert_eq!(output.status.code(), Some(0), "{text}");
    assert!(text.contains("  1. ceiba 0.0.1  "), "{text}");
    assert!(text.contains("  2. mine  "), "{text}");
    assert!(text.contains("no-force-push (ceiba, 2 rows)"), "{text}");
    assert!(
        text.contains("flutter test, mix test, ctest, just test"),
        "{text}"
    );
    assert!(
        text.contains("  guard no-force-clean (ceiba): turned off by mine"),
        "{text}"
    );
}

#[test]
fn guard_test_names_the_guard_that_refuses_a_command() {
    let home = tempfile::tempdir().expect("temp dir");
    let output = ceiba(
        home.path(),
        &["guard", "test", "cd app && git push --force"],
    );
    let text = stdout(&output);
    assert_eq!(output.status.code(), Some(0), "{text}");
    assert!(
        text.starts_with("read as: cd app | git push --force\n"),
        "{text}"
    );
    assert!(
        text.contains("refused by `no-force-push` (pack ceiba)\n  A force push"),
        "{text}"
    );
    let text = stdout(&ceiba(
        home.path(),
        &["guard", "test", "git push --force-with-lease"],
    ));
    assert!(text.ends_with("no guard refuses this command\n"), "{text}");
    let text = stdout(&ceiba(home.path(), &["guard", "test", "$TOOL run"]));
    assert!(
        text.contains("cannot be judged: the command name is a variable"),
        "{text}"
    );
    assert!(text.contains("refused by `unjudged-shell`"), "{text}");
    let text = stdout(&ceiba(
        home.path(),
        &["guard", "test", "rm $CEIBA_HOME/state.json"],
    ));
    assert!(
        text.contains("refused by `ceiba-home` (built into Ceiba)"),
        "{text}"
    );
    let output = ceiba(home.path(), &["guard", "test"]);
    assert_eq!(output.status.code(), Some(2));
}

#[test]
fn the_infra_example_pack_checks_clean_and_refuses_what_it_says() {
    let home = tempfile::tempdir().expect("temp dir");
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let builtin = root.join("pack").to_string_lossy().into_owned();
    let infra = root
        .join("examples/packs/infra")
        .to_string_lossy()
        .into_owned();
    let output = ceiba(home.path(), &["pack", "check", &builtin, &infra]);
    assert_eq!(output.status.code(), Some(0), "{}", stdout(&output));
    let guard = |command: &str| {
        let out = ceiba(
            home.path(),
            &[
                "guard", "test", "--pack", &builtin, "--pack", &infra, command,
            ],
        );
        stdout(&out)
    };
    for refused in [
        "terraform -chdir=prod destroy",
        "terraform apply -destroy",
        "terraform apply -auto-approve",
        "terraform state rm aws_s3_bucket.logs",
        "kubectl -n prod delete pod web-1",
        "kubectl scale deploy web --replicas=0",
        "helm upgrade web ./chart",
    ] {
        assert!(guard(refused).contains("(pack infra)"), "{refused}");
    }
    for passed in [
        "terraform plan -destroy",
        "terraform state list",
        "kubectl get pods",
        "kubectl scale deploy web --replicas=3",
        "helm template web ./chart",
    ] {
        assert!(guard(passed).contains("no guard refuses"), "{passed}");
    }
}
