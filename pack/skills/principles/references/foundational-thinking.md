# Foundational thinking

Apply this before you write logic: when you choose core types and data structures, when you order scaffold work and feature work, and when concurrent actors share state.

Get the data shape right before you write logic. The code that follows then becomes obvious.

- Define the core types early. Trace every access pattern. Choose structures that match the most frequent paths.
- Remove repetition in the structure. Do not chase repetition in every line.
- Before actors share state, ask what happens if another actor changes it at the same time. If the answer is not "nothing", give each actor its own state.
- Build the scaffold first. Work that helps every later phase goes first: CI, tests, shared types. Remove dead code before you build.
- Keep commits small. Give each commit one purpose.
