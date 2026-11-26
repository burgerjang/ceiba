# Architect

Use this file before code, when a change crosses a function boundary or when a quick start would lock in the wrong shape.

1. Trace every system that the change touches.
2. Sketch two or three shapes that differ in kind: types, signatures and module boundaries.
3. Pick the shape where each piece of state has one owner, each task has one way to do it, and callers need to know least.
4. If workarounds repeat, redesign instead of patching.
