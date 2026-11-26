---
name: principles
description: An index of 20 engineering principles. Read one when a playbook, a skill or the work names it.
---
# principles

Find the line that matches the work. Read only the file it names. Each path starts at the pack folder, which is the folder that holds `skills/`.

- You size a diff or want to add a layer: `skills/principles/references/laziness-protocol.md`. You order an addition or a rewrite: `skills/principles/references/subtract-before-you-add.md`
- You are about to write logic and the core types are not chosen: `skills/principles/references/foundational-thinking.md`
- A new requirement goes into an existing design: `skills/principles/references/redesign-from-first-principles.md`
- You debug: `skills/principles/references/fix-root-causes.md`. Two fixes that share one assumption failed the same check: `skills/principles/references/attack-the-premise.md`
- Code is hard to trace: `skills/principles/references/minimize-reader-load.md`
- A design decision has no precedent in the codebase: `skills/principles/references/exhaust-the-design-space.md`
- The work is not trivial and a tool can do it or prove it: `skills/principles/references/build-the-lever.md`
- Logic has state, many branches, or a shape assumption repeated across files: `skills/principles/references/model-the-domain.md`
- You wire validation or an adapter: `skills/principles/references/boundary-discipline.md`. You design types or a signature: `skills/principles/references/type-system-discipline.md`
- A command or a loop runs amid crashes and retries: `skills/principles/references/make-operations-idempotent.md`
- A new internal API arrives while old callers exist: `skills/principles/references/migrate-callers-then-delete-legacy-apis.md`
- Concurrent actors can write the same file, key or object: `skills/principles/references/separate-before-serializing-shared-state.md`
- A task is finished and you are about to say so: `skills/principles/references/prove-it-works.md`
- Work has several steps, or you order commits: `skills/principles/references/sequence-verifiable-units.md`
- You write, change or keep a test: `skills/principles/references/test-behavior-not-implementation.md`
- The context fills up: `skills/principles/references/guard-the-context-window.md`. You write the same instruction twice: `skills/principles/references/encode-lessons-in-structure.md`
