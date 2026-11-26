# Type system discipline

Apply this when you design types, review a function signature, or write code in a statically typed language. Make the compiler reject impossible states, mixed-up primitives and unhandled variants.

- Make illegal states impossible to write. Prefer one tagged union to several fields that must agree.
- Give semantic primitives their own types. If two arguments share a primitive type and mean different things, give each its own type. Validate the value once, when you create it.
- Treat external data as untyped until you parse it. JSON, RPC payloads, command-line arguments, config, environment variables and database rows go through a parse function at the boundary. The parse function returns the typed model.
- Handle every variant. Use the exhaustive match of the language. Do not add a catch-all branch that hides a new variant.
- Derive types from the schema that owns the shape. Do not write a parallel type by hand.
