# Fix root causes

Apply this when you debug. Trace each symptom back to the first place where the system went wrong. Fix it there.

The root cause is the first place where the system did something it must not do, or did not handle a state that it must handle.

- Reproduce the failure first.
- Ask "why" until the answer is a wrong decision in the code. If you are stuck, add instrumentation and read the actual state.
- Ask whether the state that triggered the symptom is legitimate. If it is, handle it where the code broke. If it must never exist, a check at the symptom hides the bug. Find what produced the state.
- A guard, a retry, a swallowed error, a clamped value or discarded state usually hides a bug. A guard is a fix only when the state it handles is legitimate.
- Fix the pattern, not one instance. Find every place with the same fault.
- If the deciding fact took a deep search, propose a cheap signal that would have shown it at first look.
