# Boundary discipline

Apply this when you wire validation, error handling or an adapter for a framework.

Validate data, narrow its type and handle its errors where it crosses a system boundary: command-line arguments, config files, environment variables, the network and external APIs.

- Parse raw data into domain types at the boundary.
- Inside the boundary, trust the types. Do not validate again. Do not add redundant null checks.
- Keep transport types and framework types out of the public surface.
- Put business logic in pure functions with no framework dependency. Keep the shell that calls them thin.

Two tests:

1. Does this data cross a boundary here? If not, the validation is redundant.
2. Can this logic be a pure function that the shell calls? If yes, extract it.
