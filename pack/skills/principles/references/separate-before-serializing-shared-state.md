# Separate before serializing shared state

Apply this when concurrent actors can write the same file, branch, key or object.

First ask: do the actors need one shared object, or does each actor publish its own facts?

- By default, give each actor its own file, key, branch or state folder.
- Merge the results only where something reads them.
- Two workers that each write their own field into one shared file still share a mutation.

Serialize access only when one shared write target is a real invariant. Then serialize it by structure: a lock file, a single writer, sequential phases or compare-and-swap.

An instruction is not concurrency control. Treat "we need a lock" as a sign to check the design first.
