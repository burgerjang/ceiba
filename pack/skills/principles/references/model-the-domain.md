# Model the domain

Apply this when you write logic with state, when code branches a lot, or when several files repeat one assumption about a shape.

Put the domain into a data structure instead of conditionals spread across the code. The right structure makes invalid states impossible to write and deletes branches.

- Use a state machine instead of scattered booleans or phase checks.
- Use a typed model instead of loose parameters.
- Use a map, a registry or a tagged union instead of branches spread across files.
- Use a reducer instead of ad hoc mutations.
- Use an index, a queue or a normalized collection when the access pattern needs one.

Do not force it. Keep boring code when its shape is clear, local and unlikely to grow. Distrust an abstraction that adds indirection and removes no branch and no invalid state.

The sign that you skipped this: a feature grows an if/else chain by one more branch, or a second boolean must stay in sync with the first.
