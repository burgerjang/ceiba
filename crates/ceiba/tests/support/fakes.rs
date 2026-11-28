//! The fake `claude` and `codex` programs, and stand-ins that keep the usage probes off the machine keychain and network.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;

/// Writes what the pane got, runs the `SessionStart` hook when `SMOKE_HOOKS=1`, prints the ready line and becomes `cat`.
const REPORT: &str = r#"
out="$SMOKE_MARKERS/$CEIBA_PANE"
hook=skipped
if [ "$SMOKE_HOOKS" = 1 ] && [ -n "$command" ]; then
  printf '{"session_id":"%s","cwd":"%s","hook_event_name":"SessionStart","source":"startup"}' "$session" "$PWD" | sh -c "$command" > "$out.hook-out" 2>&1
  hook=$?
fi
{
  printf 'pwd=%s\n' "$PWD"
  printf 'pid=%s\n' "$$"
  printf 'size=%s\n' "$(stty size 2>/dev/null)"
  printf 'session=%s\n' "$session"
  printf 'hook=%s\n' "$hook"
  printf 'CEIBA_HOME=%s\n' "$CEIBA_HOME"
  printf 'CEIBA_RULES=%s\n' "$CEIBA_RULES"
  printf 'CEIBA_RESUME_OF=%s\n' "$CEIBA_RESUME_OF"
  printf 'CODEX_HOME=%s\n' "$CODEX_HOME"
  printf 'done=1\n'
} > "$out.tmp"
mv "$out.tmp" "$out.env"
printf 'PANE-READY %s\n' "$CEIBA_PANE"
exec cat
"#;

const CLAUDE: &str = r#"#!/bin/sh
[ -n "$CEIBA_PANE" ] || exit 2
: > "$SMOKE_MARKERS/$CEIBA_PANE.args"
for arg in "$@"; do printf '%s\n' "$arg" >> "$SMOKE_MARKERS/$CEIBA_PANE.args"; done
session="fresh-$CEIBA_PANE"
plugin=""
prev=""
for arg in "$@"; do
  [ "$prev" = "--resume" ] && session="$arg"
  [ "$prev" = "--plugin-dir" ] && plugin="$arg"
  prev="$arg"
done
command=""
if [ -n "$plugin" ] && [ -f "$plugin/hooks/hooks.json" ]; then
  line=$(awk '/"SessionStart":/ {found=1} found && /"command":/ {print; exit}' "$plugin/hooks/hooks.json")
  command=$(printf '%s\n' "$line" | sed -e 's/^ *"command": *"//' -e 's/",\{0,1\} *$//')
fi
"#;

const CODEX: &str = r#"#!/bin/sh
[ -n "$CEIBA_PANE" ] || exit 2
: > "$SMOKE_MARKERS/$CEIBA_PANE.args"
for arg in "$@"; do printf '%s\n' "$arg" >> "$SMOKE_MARKERS/$CEIBA_PANE.args"; done
session="fresh-$CEIBA_PANE"
[ "$1" = resume ] && session="$2"
command=""
for arg in "$@"; do
  case "$arg" in
    hooks.SessionStart=*) command=$(printf '%s\n' "$arg" | sed -n 's/^hooks\.SessionStart=\[{hooks=\[{type="command",command="\(.*\)"\(,timeout=[0-9]*\)\{0,1\}}\]}\]$/\1/p') ;;
  esac
done
"#;

const REFUSE: &str = "#!/bin/sh\nexit 44\n";

fn script(dir: &Path, name: &str, body: &str) {
    let path = dir.join(name);
    std::fs::write(&path, body).expect("write a fake program");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
}

/// Puts the fakes in `dir`, which comes first on the PATH of the screen and of every pane.
pub fn install(dir: &Path) {
    std::fs::create_dir_all(dir).expect("bin folder");
    script(dir, "claude", &format!("{CLAUDE}{REPORT}"));
    script(dir, "codex", &format!("{CODEX}{REPORT}"));
    script(dir, "security", REFUSE);
    script(dir, "curl", REFUSE);
}
