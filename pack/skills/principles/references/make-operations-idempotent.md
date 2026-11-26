# Make operations idempotent

Apply this when you design a command, a lifecycle step or a processing loop that runs amid crashes, restarts and retries.

Every operation that changes state must reach the correct state however many times it runs, and wherever the previous run stopped.

- Derive each step from the state that exists, not from what the previous run meant to do.
- Read the current state. Compare it with the goal. Apply only the difference.
- A run can leave things behind: a lock, a temporary file, a half-written record, a claimed job. The next run must recognize each of them as stale, from evidence that holds wherever the previous run stopped.
- Write to a temporary path. Then rename the file into place.

The test: what happens if this runs twice? What happens if the previous run crashed at each possible point? If the answer depends on what was left behind, add a step that reconciles it.
